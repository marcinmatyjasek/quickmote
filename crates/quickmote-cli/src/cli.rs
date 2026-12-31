//! Command-line argument parsing and configuration types for `quickmote-cli`.

use std::net::SocketAddr;
use std::path::PathBuf;

use quickmote_apps::catalog::LaunchPolicy;
use quickmote_capture::DEFAULT_PORTAL_PROFILE;
use quickmote_core::{
    DeviceFingerprint, DevicePermissions, PermissionPreset, RequestedSessionKind, Role,
    DEFAULT_PAIRING_TTL_SECS, DEFAULT_RECONNECT_WINDOW,
};
use quickmote_media::{Codec, QualityProfile};
use quickmote_transport::{CertificateFingerprint, DEFAULT_MAX_IDLE_TIMEOUT};

use crate::error::M2Error;

/// Piecewise-linear 60 FPS bitrate anchors `(pixels, kbps)` for HEVC and AV1.
const HEVC_BITRATE_ANCHORS_60FPS: [(u64, u32); 5] = [
    (921_600, 7_000),
    (2_073_600, 14_000),
    (3_686_400, 24_000),
    (7_372_800, 46_000),
    (8_294_400, 52_000),
];

/// Piecewise-linear 60 FPS bitrate anchors `(pixels, kbps)` for H.264.
const H264_BITRATE_ANCHORS_60FPS: [(u64, u32); 5] = [
    (921_600, 10_000),
    (2_073_600, 20_000),
    (3_686_400, 32_000),
    (7_372_800, 52_000),
    (8_294_400, 60_000),
];

/// Interpolates a smooth 60 FPS target bitrate (in kbps) across piecewise-linear pixel anchors.
fn interpolate_60fps_bitrate_kbps(pixels: u64, anchors: &[(u64, u32); 5]) -> u32 {
    let (first_px, first_kbps) = anchors[0];
    if pixels <= first_px {
        let scaled = (u128::from(first_kbps) * u128::from(pixels) + u128::from(first_px) / 2)
            / u128::from(first_px);
        return u32::try_from(scaled)
            .unwrap_or(first_kbps)
            .clamp(4_000, 90_000);
    }

    for window in anchors.windows(2) {
        let (p0, b0) = window[0];
        let (p1, b1) = window[1];
        if pixels <= p1 {
            let span_px = u128::from(p1 - p0);
            let offset_px = u128::from(pixels - p0);
            let span_kbps = u128::from(b1 - b0);
            let interp = u128::from(b0) + (span_kbps * offset_px + span_px / 2) / span_px;
            return u32::try_from(interp).unwrap_or(b1).clamp(4_000, 90_000);
        }
    }

    let (p_prev, b_prev) = anchors[anchors.len() - 2];
    let (p_last, b_last) = anchors[anchors.len() - 1];
    let span_px = u128::from(p_last - p_prev);
    let extra_px = u128::from(pixels - p_last);
    let span_kbps = u128::from(b_last - b_prev);
    let extrap = u128::from(b_last) + (span_kbps * extra_px + span_px / 2) / span_px;
    u32::try_from(extrap).unwrap_or(90_000).clamp(4_000, 90_000)
}

/// Computes an appropriate default average video bitrate (in kbps) for desktop/coding workloads
/// based on capture resolution, target frame rate, and codec when `--bitrate-kbps` is not
/// explicitly specified on the command line.
#[must_use]
pub fn recommended_bitrate_kbps(width: u32, height: u32, fps: u32, codec: Codec) -> u32 {
    let pixels = u64::from(width.max(1)).saturating_mul(u64::from(height.max(1)));
    let anchors = match codec {
        Codec::Hevc | Codec::Av1 => &HEVC_BITRATE_ANCHORS_60FPS,
        Codec::H264 => &H264_BITRATE_ANCHORS_60FPS,
    };
    let base_60fps_kbps = interpolate_60fps_bitrate_kbps(pixels, anchors);
    let effective_fps = fps.clamp(15, 120);
    let scaled = (u64::from(base_60fps_kbps) * u64::from(effective_fps) + 30) / 60;
    u32::try_from(scaled)
        .unwrap_or(base_60fps_kbps)
        .clamp(4_000, 90_000)
}

/// Output serialization format selected on the command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    /// Human-readable plain text report.
    Text,
    /// Machine-readable RFC 8259 JSON report.
    Json,
}

/// Capture source selection for the `host` subcommand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostSourceChoice {
    /// Deterministic in-process test-pattern generator.
    Synthetic,
    /// Linux Wayland ScreenCast portal + PipeWire capture.
    Wayland,
    /// macOS live ScreenCaptureKit display capture (`QuickmoteMacCapture`).
    MacOs,
    /// Automatic selection for the current host platform.
    Auto,
}

/// Encoder backend selection for `host` and `loopback-bench`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderChoice {
    /// Hardware-first negotiation with software `libx264` fallback.
    Auto,
    /// Linux VA-API hardware H.264 encoder (`h264_vaapi`).
    VaApi,
    /// NVIDIA NVENC hardware H.264 encoder (`h264_nvenc`).
    Nvenc,
    /// macOS VideoToolbox hardware H.264 encoder (`h264_videotoolbox`).
    VideoToolbox,
    /// Software x264 H.264 encoder (`libx264`).
    X264,
    /// Deterministic in-memory fake H.264 encoder.
    Fake,
}

/// Decoder backend selection for `client` and `loopback-bench`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecoderChoice {
    /// Hardware-first selection with CPU software H.264 fallback.
    Auto,
    /// macOS VideoToolbox hardware H.264 decoder.
    VideoToolbox,
    /// CPU software H.264 decoder.
    Software,
    /// Deterministic in-memory fake H.264 decoder.
    Fake,
}

/// Frame presentation sink selection for the `client` subcommand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderSinkChoice {
    /// Headless pixel validation and benchmark sink.
    Headless,
    /// Native macOS SwiftUI viewer window spawned over `QM2F`/`QM2H`/`QM2M`/`QM2E` stdin pipe.
    MacOsWindow,
    /// Native Linux GTK4 viewer window spawned over `QM2F`/`QM2M`/`QM2E` stdin pipe (`apps/linux-viewer`).
    LinuxWindow,
    /// Binary `QM2F`/`QM2H`/`QM2M`/`QM2E` video stream on stdout and `QM3P`/`QM3I`/`QM3T` input on stdin
    /// for in-process desktop app hosting (e.g. `Quickmote.app` on macOS).
    StdioPipe,
}

/// UI language for the native macOS viewer window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewerLang {
    /// English (`"en"`).
    En,
    /// Polish (`"pl"`).
    Pl,
}

impl ViewerLang {
    /// Returns the canonical lowercase BCP-47 short language code (`"en"` or `"pl"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Pl => "pl",
        }
    }
}

/// Wayland ScreenCast D-Bus backend preference for `--source wayland`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaylandBackendChoice {
    /// Try direct GNOME Mutter ScreenCast first (zero picker), falling back to `xdg-desktop-portal`.
    Auto,
    /// Require direct GNOME `org.gnome.Mutter.ScreenCast`.
    Mutter,
    /// Require `org.freedesktop.portal.ScreenCast` (`restore_token` lifecycle).
    Portal,
}

/// Wayland ScreenCast portal source type selection for `--source wayland`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortalSourceChoice {
    /// Physical monitor output (`PortalSourceType::Monitor`).
    Monitor,
    /// Compositor-created virtual monitor (`PortalSourceType::Virtual`).
    Virtual,
}

/// Host remote input injector selection for `--input`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputInjectorChoice {
    /// Automatic host selection (Wayland RemoteDesktop on Linux; CoreGraphics CGEvent on macOS with `--source macos`, fake otherwise).
    Auto,
    /// Require live Linux Wayland RemoteDesktop injection (`mutter` / `portal`).
    Wayland,
    /// Require live macOS CoreGraphics `CGEvent` injection (`AXIsProcessTrusted` preflight).
    MacOs,
    /// Deterministic in-memory recording injector for benchmarks and tests.
    Fake,
    /// Disable host input control completely and omit `FeatureFlags::INPUT_CONTROL`.
    None,
}

/// Wayland RemoteDesktop D-Bus backend preference for `--input-backend`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputBackendChoice {
    /// Try GNOME `org.gnome.Mutter.RemoteDesktop` first, falling back to XDG Desktop Portal.
    Auto,
    /// Require direct GNOME `org.gnome.Mutter.RemoteDesktop`.
    Mutter,
    /// Require `org.freedesktop.portal.RemoteDesktop`.
    Portal,
}

/// Client keyboard mapping mode for `--input-mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputModeChoice {
    /// Automatically remap standard macOS Command shortcuts to Linux Ctrl and Polish diacritics to Unicode text.
    AutoTranslate,
    /// Forward macOS keycodes 1:1 to physical Linux evdev keycodes without shortcut remapping.
    Physical,
}

impl InputModeChoice {
    /// Returns the canonical lowercase CLI identifier (`"auto-translate"` or `"physical"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AutoTranslate => "auto-translate",
            Self::Physical => "physical",
        }
    }
}

/// Host input routing mode for macOS Seamless Apps windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AppInputModeChoice {
    /// Route events directly to the captured window's process without moving the Mac cursor (default).
    #[default]
    Background,
    /// Activate the captured app and post events at global display coordinates so hover and menus work.
    Foreground,
}

impl AppInputModeChoice {
    /// Returns the canonical lowercase CLI identifier (`"background"` or `"foreground"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Background => "background",
            Self::Foreground => "foreground",
        }
    }
}

/// Host cursor capture mode for remote desktop sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorModeChoice {
    /// Hide host cursor in captured video and negotiate [`quickmote_protocol::FeatureFlags::CLIENT_CURSOR`] so the
    /// viewer renders a 0 ms native local cursor without double-cursor ghosting (default).
    Local,
    /// Embed the host OS cursor inside captured video frames; viewers hide their local cursor.
    Embedded,
}

impl CursorModeChoice {
    /// Returns the canonical lowercase CLI identifier (`"local"` or `"embedded"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Embedded => "embedded",
        }
    }
}

/// Resolution scaling policy for host video capture when explicit `--width`/`--height` are not set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ResolutionScaleChoice {
    /// Platform default automatic resolution selection.
    #[default]
    Auto,
    /// Native display resolution (100%).
    Native,
    /// Scale capture dimensions to 75% (even dimensions >= 2).
    Scale75,
    /// Scale capture dimensions to 50% (even dimensions >= 2).
    Scale50,
}

impl ResolutionScaleChoice {
    /// Returns the canonical lowercase CLI identifier (`"auto"`, `"native"`, `"75"`, or `"50"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Native => "native",
            Self::Scale75 => "75",
            Self::Scale50 => "50",
        }
    }

    /// Returns the scaling percentage (`100` for `Auto`/`Native`, `75` for `Scale75`, `50` for `Scale50`).
    #[must_use]
    pub const fn scale_percent(self) -> u32 {
        match self {
            Self::Auto | Self::Native => 100,
            Self::Scale75 => 75,
            Self::Scale50 => 50,
        }
    }

    /// Scales `(width, height)` according to this policy while guaranteeing even dimensions >= 2.
    #[must_use]
    pub const fn scale_dimensions(self, width: u32, height: u32) -> (u32, u32) {
        let (scaled_w, scaled_h) = match self {
            Self::Auto | Self::Native => (width, height),
            Self::Scale75 => (
                ((width as u64).saturating_mul(3) / 4) as u32,
                ((height as u64).saturating_mul(3) / 4) as u32,
            ),
            Self::Scale50 => (width / 2, height / 2),
        };
        let even_w = if (scaled_w & !1) < 2 {
            2
        } else {
            scaled_w & !1
        };
        let even_h = if (scaled_h & !1) < 2 {
            2
        } else {
            scaled_h & !1
        };
        (even_w, even_h)
    }
}

/// Parsed options for the `host` subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostCliConfig {
    /// Explicit socket address to bind the QUIC server on (Tailscale IP, or loopback with `--allow-loopback`).
    pub bind: SocketAddr,
    /// Permit explicit loopback bind addresses (`127.0.0.1` / `::1`) in addition to Tailscale IPs.
    pub allow_loopback: bool,
    /// Capture source selection (default: [`HostSourceChoice::Auto`]).
    pub source: HostSourceChoice,
    /// Wayland ScreenCast D-Bus backend preference (default: [`WaylandBackendChoice::Auto`]).
    pub wayland_backend: WaylandBackendChoice,
    /// When `true`, forbid interactive Wayland portal pickers (default: `false`).
    pub unattended: bool,
    /// Wayland ScreenCast source type (default: [`PortalSourceChoice::Monitor`]).
    pub portal_source: PortalSourceChoice,
    /// Logical restore-token store profile name (default: `"default"`).
    pub profile: String,
    /// Video encoder backend choice (default: [`EncoderChoice::Auto`]).
    pub encoder: EncoderChoice,
    /// Frame width in pixels (default: `1280`; macOS live capture uses native aspect-preserving resolution up to `3840x2160` unless explicitly overridden).
    pub width: u32,
    /// Frame height in pixels (default: `720`; macOS live capture uses native aspect-preserving resolution up to `3840x2160` unless explicitly overridden).
    pub height: u32,
    /// Whether `--width` or `--height` was explicitly specified on the command line.
    pub explicit_dimensions: bool,
    /// Optional explicit macOS `CGDirectDisplayID` to capture and target for input injection.
    pub display_id: Option<u32>,
    /// Target frame rate in frames per second (default: `60`).
    pub fps: u32,
    /// Target average encoding bitrate in kilobits per second (default: `12000`; automatically
    /// scaled by capture resolution, frame rate, and codec when `--bitrate-kbps` is not explicitly specified).
    pub bitrate_kbps: u32,
    /// Whether `--bitrate-kbps` was explicitly specified on the command line.
    pub explicit_bitrate: bool,
    /// High-level streaming quality profile (default: [`QualityProfile::Auto`]).
    pub quality_profile: QualityProfile,
    /// Capture resolution scaling policy when `--width`/`--height` are not explicitly set
    /// (default: [`ResolutionScaleChoice::Auto`]).
    pub resolution_scale: ResolutionScaleChoice,
    /// Maximum frames to stream (`0` = stream continuously until client disconnects or Ctrl+C).
    pub frames: u64,
    /// Pace synthetic frame generation to real-time `fps` intervals (default: `false`).
    pub pace_realtime: bool,
    /// Host remote input injector selection (default: [`InputInjectorChoice::Auto`]).
    pub input: InputInjectorChoice,
    /// Wayland RemoteDesktop D-Bus backend preference (default: [`InputBackendChoice::Auto`]).
    pub input_backend: InputBackendChoice,
    /// Host cursor rendering strategy (default: [`CursorModeChoice::Local`] for 0 ms client cursor).
    pub cursor: CursorModeChoice,
    /// Input routing mode for macOS Seamless Apps windows (default: [`AppInputModeChoice::Background`]).
    pub app_input_mode: AppInputModeChoice,
    /// QUIC maximum idle timeout in seconds (`0` disables idle timeout; default: `120`).
    pub idle_timeout_secs: u64,
    /// Optional Quickmote configuration directory for persistent host identity and trust store.
    pub config_dir: Option<PathBuf>,
    /// When `true` (or when `config_dir` is explicitly provided), enforce persistent mutual-TLS
    /// identity, trust-store pairing/permissions/revocation, host state restoration, and clipboard sync.
    pub require_trust: bool,
    /// When `true`, stay listening across sequential client sessions until interrupted (used by the desktop app host toggle).
    pub serve: bool,
    /// Output format for the final host summary report (default: [`OutputFormat::Text`]).
    pub output_format: OutputFormat,
}

/// Parsed options for the `client` subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientCliConfig {
    /// Target Quickmote host socket address to connect to over QUIC.
    pub connect: SocketAddr,
    /// Permit explicit loopback target addresses (`127.0.0.1` / `::1`) in addition to Tailscale IPs.
    pub allow_loopback: bool,
    /// Optional pinned SHA-256 TLS certificate fingerprint; when `None`, uses prototype TOFU.
    pub fingerprint: Option<CertificateFingerprint>,
    /// Video decoder backend selection (default: [`DecoderChoice::Auto`]).
    pub decoder: DecoderChoice,
    /// Presentation sink choice (default: [`RenderSinkChoice::Headless`]).
    pub render: RenderSinkChoice,
    /// Optional explicit path to the native `QuickmoteViewer` binary.
    pub viewer_bin: Option<PathBuf>,
    /// Viewer UI language (`en` or `pl`; default: [`ViewerLang::En`]).
    pub lang: ViewerLang,
    /// Maximum frames to render (`0` = continue until the host ends the stream or Ctrl+C).
    pub max_frames: u64,
    /// Preferred stream width in pixels advertised to the host (`0` = unspecified/unknown).
    pub preferred_width: u32,
    /// Preferred stream height in pixels advertised to the host (`0` = unspecified/unknown).
    pub preferred_height: u32,
    /// Whether M3 remote mouse and keyboard input forwarding is enabled (default: `true`).
    pub enable_input: bool,
    /// Keyboard translation strategy used when forwarding macOS key events (default: [`InputModeChoice::AutoTranslate`]).
    pub input_mode: InputModeChoice,
    /// QUIC maximum idle timeout in seconds (`0` disables idle timeout; default: `120`).
    pub idle_timeout_secs: u64,
    /// Output format for the final client session report (default: [`OutputFormat::Text`]).
    pub output_format: OutputFormat,
}

/// Parsed options for the `loopback-bench` subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackBenchConfig {
    /// Frame width in pixels (default: `640`).
    pub width: u32,
    /// Frame height in pixels (default: `360`).
    pub height: u32,
    /// Target frame rate in frames per second (default: `60`).
    pub fps: u32,
    /// Target average encoding bitrate in kilobits per second (default: `4000`).
    pub bitrate_kbps: u32,
    /// Total number of frames to stream over QUIC loopback (default: `30`).
    pub frames: u64,
    /// Video encoder backend selection (default: [`EncoderChoice::Auto`]).
    pub encoder: EncoderChoice,
    /// Video decoder backend selection (default: [`DecoderChoice::Auto`]).
    pub decoder: DecoderChoice,
    /// Pace synthetic frame capture at real-time `fps` intervals (default: `false`).
    pub pace_realtime: bool,
    /// Output format for the benchmark report (default: [`OutputFormat::Text`]).
    pub output_format: OutputFormat,
}

impl Default for LoopbackBenchConfig {
    fn default() -> Self {
        Self {
            width: 640,
            height: 360,
            fps: 60,
            bitrate_kbps: 4000,
            frames: 30,
            encoder: EncoderChoice::Auto,
            decoder: DecoderChoice::Auto,
            pace_realtime: false,
            output_format: OutputFormat::Text,
        }
    }
}

/// Parsed options for the `click-latency-bench` subcommand.
#[derive(Debug, Clone, PartialEq)]
pub struct ClickLatencyBenchConfig {
    /// Frame width in pixels (default: `1280`).
    pub width: u32,
    /// Frame height in pixels (default: `720`).
    pub height: u32,
    /// Target frame rate in frames per second (default: `60`).
    pub fps: u32,
    /// Number of click-to-display latency probes to execute (default: `20`).
    pub clicks: u32,
    /// Video encoder backend selection for loopback mode (default: [`EncoderChoice::Auto`]).
    pub encoder: EncoderChoice,
    /// Video decoder backend selection (default: [`DecoderChoice::Auto`]).
    pub decoder: DecoderChoice,
    /// Target average encoding bitrate in kilobits per second (default: `6000`).
    pub bitrate_kbps: u32,
    /// Per-click visual response timeout in milliseconds (default: `1000`).
    pub timeout_ms: u64,
    /// Euclidean RGB color-distance threshold for detecting a box color flip (default: `80.0`).
    pub color_threshold: f64,
    /// Pace synthetic frame capture at real-time `fps` intervals in loopback mode (default: `false`).
    pub pace_realtime: bool,
    /// Optional remote host QUIC socket address for live click-to-display measurement.
    pub connect: Option<SocketAddr>,
    /// Pinned SHA-256 TLS fingerprint of the remote host (required when `--connect` is specified).
    pub fingerprint: Option<CertificateFingerprint>,
    /// Permit loopback addresses when `--connect` is set (default: `false`).
    pub allow_loopback: bool,
    /// Output format for the click-latency benchmark report (default: [`OutputFormat::Text`]).
    pub output_format: OutputFormat,
}

impl Default for ClickLatencyBenchConfig {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            fps: 60,
            clicks: 20,
            encoder: EncoderChoice::Auto,
            decoder: DecoderChoice::Auto,
            bitrate_kbps: 6000,
            timeout_ms: 1000,
            color_threshold: 80.0,
            pace_realtime: false,
            connect: None,
            fingerprint: None,
            allow_loopback: false,
            output_format: OutputFormat::Text,
        }
    }
}

/// Parsed options for the `m4-matrix-bench` subcommand.
#[derive(Debug, Clone, PartialEq)]
pub struct M4MatrixBenchConfig {
    /// Frame width in pixels (default: `1280`).
    pub width: u32,
    /// Frame height in pixels (default: `720`).
    pub height: u32,
    /// Target frame rate in frames per second (default: `60`).
    pub fps: u32,
    /// Number of click-to-display latency probes in the clean baseline scenario (default: `10`).
    pub clicks: u32,
    /// Video encoder backend selection (default: [`EncoderChoice::Auto`]).
    pub encoder: EncoderChoice,
    /// Video decoder backend selection (default: [`DecoderChoice::Auto`]).
    pub decoder: DecoderChoice,
    /// Target average encoding bitrate in kilobits per second (default: `6000`).
    pub bitrate_kbps: u32,
    /// Stochastic packet-loss percentage for the isolated packet-loss scenario (default: `3.0`).
    pub loss_pct: f64,
    /// Egress bandwidth cap in kbps for the isolated reduced-bandwidth scenario (default: `2500`).
    pub bandwidth_kbps: u32,
    /// Pace synthetic frame capture at real-time `fps` intervals (default: `false`).
    pub pace_realtime: bool,
    /// Output format for the M4 matrix report (default: [`OutputFormat::Text`]).
    pub output_format: OutputFormat,
}

impl Default for M4MatrixBenchConfig {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            fps: 60,
            clicks: 10,
            encoder: EncoderChoice::Auto,
            decoder: DecoderChoice::Auto,
            bitrate_kbps: 6000,
            loss_pct: 3.0,
            bandwidth_kbps: 2500,
            pace_realtime: false,
            output_format: OutputFormat::Text,
        }
    }
}

/// Parsed options for the `compare-rustdesk` subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompareRustDeskConfig {
    /// When `true`, print a ready-to-fill `RustDeskMeasurement` JSON template and exit `0`.
    pub template: bool,
    /// Path to a Quickmote `click-latency-bench --json` or `m4-matrix-bench --json` report.
    pub quickmote_path: Option<PathBuf>,
    /// Path to a `RustDeskMeasurement` JSON file recorded under identical conditions.
    pub rustdesk_path: Option<PathBuf>,
    /// Output format for the comparison report (default: [`OutputFormat::Text`]).
    pub output_format: OutputFormat,
}

impl Default for CompareRustDeskConfig {
    fn default() -> Self {
        Self {
            template: false,
            quickmote_path: None,
            rustdesk_path: None,
            output_format: OutputFormat::Text,
        }
    }
}

/// Parsed options for the `verify-macos` subcommand (Milestone M5 macOS host audit).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyMacOsConfig {
    /// Capture and loopback benchmark width in pixels (default: `1280`).
    pub width: u32,
    /// Capture and loopback benchmark height in pixels (default: `720`).
    pub height: u32,
    /// Target frame rate in frames per second (default: `60`).
    pub fps: u32,
    /// Number of live ScreenCaptureKit + VideoToolbox frames to measure (default: `30`).
    pub frames: u64,
    /// Number of click-to-display latency probes in the macOS QUIC loopback run (default: `10`).
    pub clicks: u32,
    /// Target average encoding bitrate in kilobits per second (default: `6000`).
    pub bitrate_kbps: u32,
    /// Pace synthetic loopback capture at target FPS (default: `false`).
    pub pace_realtime: bool,
    /// Optional explicit path to the `QuickmoteMacCapture` Swift helper executable.
    pub capture_bin: Option<PathBuf>,
    /// Output format for the M5 macOS host verification report (default: [`OutputFormat::Text`]).
    pub output_format: OutputFormat,
}

impl Default for VerifyMacOsConfig {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            fps: 60,
            frames: 30,
            clicks: 10,
            bitrate_kbps: 6000,
            pace_realtime: false,
            capture_bin: None,
            output_format: OutputFormat::Text,
        }
    }
}

/// Operation requested under the `devices` MVP subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DevicesAction {
    /// List paired, favorite, and discovered Tailscale devices.
    List {
        /// Optional case-insensitive substring search filter.
        search: Option<String>,
        /// When `true`, restrict listing to favorite devices only.
        favorites_only: bool,
    },
    /// Manually register or update a paired device in the trust store.
    Add {
        /// Human-readable device display name.
        name: String,
        /// Target host socket address (`ip:port`).
        addr: String,
        /// Pinned SHA-256 certificate fingerprint.
        fingerprint: DeviceFingerprint,
        /// Granted per-device permissions.
        permissions: DevicePermissions,
        /// Whether to mark the device as a favorite.
        favorite: bool,
    },
    /// Update permissions for an existing paired device.
    SetPermissions {
        /// Stable device identifier (`device_id`).
        device_id: String,
        /// New permission bitmask.
        permissions: DevicePermissions,
    },
    /// Set or clear the favorite flag for an existing paired device.
    SetFavorite {
        /// Stable device identifier (`device_id`).
        device_id: String,
        /// Target favorite state.
        favorite: bool,
    },
    /// Immediately revoke trust for an existing paired device.
    Revoke {
        /// Stable device identifier (`device_id`).
        device_id: String,
    },
}

/// Parsed options for the `devices` MVP subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevicesCliConfig {
    /// Optional explicit Quickmote configuration directory overriding defaults.
    pub config_dir: Option<PathBuf>,
    /// Selected device management action.
    pub action: DevicesAction,
    /// Output serialization format (default: [`OutputFormat::Text`]).
    pub output_format: OutputFormat,
}

/// Operation requested under the `pair` MVP subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairAction {
    /// Generate a single-use pairing code and `quickmote://pair?...` QR payload URI on the host.
    Generate {
        /// Keep this invitation inactive until explicitly approved by the host.
        require_approval: bool,
        /// Human-readable host name advertised in the pairing challenge.
        name: String,
        /// Reachable host socket address (`ip:port`) advertised in the pairing challenge.
        addr: String,
        /// Challenge lifetime in seconds (default: `300`).
        ttl_secs: u64,
    },
    /// Enable a desktop invitation after comparing the code on both screens.
    Approve,
    /// Redeem an active pairing code on the host and register the peer in the trust store.
    Accept {
        /// Single-use pairing code to redeem.
        code: String,
        /// Human-readable display name for the newly paired peer.
        peer_name: String,
        /// Pinned SHA-256 certificate fingerprint of the peer.
        peer_fingerprint: DeviceFingerprint,
        /// Granted permissions for the peer (default: [`DevicePermissions::mvp_default`]).
        permissions: DevicePermissions,
    },
    /// Perform one-step mutual-TLS pairing with a remote Quickmote host over QUIC using its
    /// single-use pairing code (`quickmote-cli pair --remote <ip:port> --code <XXXX-XXXX>`).
    Remote {
        /// Remote host QUIC socket address (`ip:port`).
        remote_addr: SocketAddr,
        /// Single-use pairing code shown by the host.
        code: String,
        /// Human-readable name for this client device sent to the host.
        client_name: String,
        /// Optional friendly override name to store for the host in this client's trust store.
        host_name_override: Option<String>,
        /// Optional expected host SHA-256 fingerprint (e.g. from QR URI).
        expected_fingerprint: Option<CertificateFingerprint>,
        /// Whether to mark the paired host as a favorite immediately.
        favorite: bool,
        /// Permit loopback target addresses for local testing.
        allow_loopback: bool,
    },
}

/// Parsed options for the `pair` MVP subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairCliConfig {
    /// Optional explicit Quickmote configuration directory overriding defaults.
    pub config_dir: Option<PathBuf>,
    /// When `true`, operate strictly in memory without writing files to disk.
    pub portable: bool,
    /// Selected pairing action (generate or accept).
    pub action: PairAction,
    /// Output serialization format (default: [`OutputFormat::Text`]).
    pub output_format: OutputFormat,
}

/// Parsed options for the `connect <target>` MVP subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectCliConfig {
    /// Target paired device name, device ID, or direct `ip:port` socket address.
    pub target: String,
    /// Optional explicit Quickmote configuration directory overriding defaults.
    pub config_dir: Option<PathBuf>,
    /// Run client in portable mode (no persistent files unless `remember_pairing` is also set).
    pub portable: bool,
    /// Persist portable pairing credentials into `config_dir` when `--portable` is set.
    pub remember_pairing: bool,
    /// Read a one-time code from stdin and pair with this session identity.
    pub pair_code_stdin: bool,
    /// Maximum automatic reconnection window in seconds (default: `120`).
    pub reconnect_window_secs: u64,
    /// Permit explicit loopback target addresses (`127.0.0.1` / `::1`) in addition to Tailscale IPs.
    pub allow_loopback: bool,
    /// Optional explicit pinned server TLS SHA-256 fingerprint for direct `ip:port` connections.
    pub fingerprint: Option<CertificateFingerprint>,
    /// Video decoder backend selection (default: [`DecoderChoice::Auto`]).
    pub decoder: DecoderChoice,
    /// Frame presentation sink selection (default: [`RenderSinkChoice::Headless`]).
    pub render: RenderSinkChoice,
    /// Optional explicit path to the native viewer binary or script.
    pub viewer_bin: Option<PathBuf>,
    /// Viewer UI language (`en` or `pl`; default: [`ViewerLang::En`]).
    pub lang: ViewerLang,
    /// Maximum frames to render (`0` = continue until the host ends the stream or Ctrl+C).
    pub max_frames: u64,
    /// Preferred stream width in pixels advertised to the host (`0` = unspecified/unknown).
    pub preferred_width: u32,
    /// Preferred stream height in pixels advertised to the host (`0` = unspecified/unknown).
    pub preferred_height: u32,
    /// Whether remote input forwarding is enabled (default: `true`).
    pub enable_input: bool,
    /// Keyboard mapping mode (default: [`InputModeChoice::AutoTranslate`]).
    pub input_mode: InputModeChoice,
    /// QUIC maximum idle timeout in seconds (`0` disables idle timeout; default: `120`).
    pub idle_timeout_secs: u64,
    /// Output serialization format (default: [`OutputFormat::Text`]).
    pub output_format: OutputFormat,
}

/// Parsed options for the `status` MVP subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusCliConfig {
    /// Optional explicit Quickmote configuration directory overriding defaults.
    pub config_dir: Option<PathBuf>,
    /// When `true`, inspect ephemeral portable identity without persisting files.
    pub portable: bool,
    /// Output serialization format (default: [`OutputFormat::Text`]).
    pub output_format: OutputFormat,
}

/// Parsed options for the `disconnect [target]` MVP subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisconnectCliConfig {
    /// Optional target session ID, device name, device ID, or address.
    pub target: Option<String>,
    /// Optional explicit Quickmote configuration directory overriding defaults.
    pub config_dir: Option<PathBuf>,
    /// Output serialization format (default: [`OutputFormat::Text`]).
    pub output_format: OutputFormat,
}

/// Parsed options for the `diagnostics` MVP subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticsCliConfig {
    /// Optional explicit Quickmote configuration directory overriding defaults.
    pub config_dir: Option<PathBuf>,
    /// Output serialization format (default: [`OutputFormat::Text`]).
    pub output_format: OutputFormat,
}

/// Parsed options for the `wake <target>` MVP subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeCliConfig {
    /// Target paired device name or device ID to look up.
    pub target: String,
    /// Optional explicit Quickmote configuration directory overriding defaults.
    pub config_dir: Option<PathBuf>,
    /// Output serialization format (default: [`OutputFormat::Text`]).
    pub output_format: OutputFormat,
}

/// Parsed options for the `verify-mvp` Milestone M6 end-to-end verification subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyMvpConfig {
    /// Video stream width in pixels for loopback performance verification (default: `1280`).
    pub width: u32,
    /// Video stream height in pixels for loopback performance verification (default: `720`).
    pub height: u32,
    /// Target frame rate in frames per second (default: `60`).
    pub fps: u32,
    /// Number of frames streamed during time-to-usable and drop-rate measurement (default: `20`).
    pub frames: u64,
    /// Number of click-to-display latency probes (default: `8`).
    pub clicks: u32,
    /// Target average encoding bitrate in kilobits per second (default: `6000`).
    pub bitrate_kbps: u32,
    /// Pace synthetic capture at target FPS (default: `false`).
    pub pace_realtime: bool,
    /// Output serialization format (default: [`OutputFormat::Text`]).
    pub output_format: OutputFormat,
}

impl Default for VerifyMvpConfig {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            fps: 60,
            frames: 20,
            clicks: 8,
            bitrate_kbps: 6000,
            pace_realtime: false,
            output_format: OutputFormat::Text,
        }
    }
}

/// Launch policy selection for `quickmote-cli apps launch --policy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AppsLaunchPolicyChoice {
    /// Reuse a running window if present, otherwise launch a new instance.
    #[default]
    ReuseOrLaunch,
    /// Only attach to existing windows; never spawn a new instance.
    AttachOnly,
    /// Always launch a new instance even if windows already exist.
    AlwaysNew,
    /// Prompt the user when running instances exist.
    Ask,
}

impl AppsLaunchPolicyChoice {
    /// Returns the canonical lowercase CLI token for this launch policy.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReuseOrLaunch => "reuse-or-launch",
            Self::AttachOnly => "attach-only",
            Self::AlwaysNew => "always-new",
            Self::Ask => "ask",
        }
    }

    /// Converts this CLI choice into a [`LaunchPolicy`].
    #[must_use]
    pub const fn to_launch_policy(self) -> LaunchPolicy {
        match self {
            Self::ReuseOrLaunch => LaunchPolicy::ReuseOrLaunch,
            Self::AttachOnly => LaunchPolicy::AttachOnly,
            Self::AlwaysNew => LaunchPolicy::AlwaysNew,
            Self::Ask => LaunchPolicy::Ask,
        }
    }
}

/// Operation requested under the `apps` Seamless Apps subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppsAction {
    /// Lazily discover and list applications in the Seamless Apps catalog.
    Catalog {
        /// Optional target paired host device ID or name.
        target: Option<String>,
        /// Optional case-insensitive search filter.
        search: Option<String>,
        /// Whether running application status should be included (default: `true`).
        include_running: bool,
        /// Permit explicit loopback target addresses for local testing.
        allow_loopback: bool,
    },
    /// Enumerate live application windows honoring host OS capability limits.
    Windows {
        /// Optional target paired host device ID or name.
        target: Option<String>,
        /// Permit explicit loopback target addresses for local testing.
        allow_loopback: bool,
    },
    /// Validate policy/arguments and resolve a Seamless App launch plan.
    Launch {
        /// Target paired host device ID, name, or address.
        target: String,
        /// Target allowlisted application identifier.
        app_id: String,
        /// Frame presentation sink choice (default: [`RenderSinkChoice::Headless`]).
        render: RenderSinkChoice,
        /// Optional explicit path to the native viewer binary or script.
        viewer_bin: Option<PathBuf>,
        /// Viewer UI language (`en` or `pl`; default: [`ViewerLang::En`]).
        lang: ViewerLang,
        /// Keyboard mapping mode (default: [`InputModeChoice::AutoTranslate`]).
        input_mode: InputModeChoice,
        /// Optional validated project shortcut identifier.
        project_id: Option<String>,
        /// Launch policy governing existing window reuse (default: [`AppsLaunchPolicyChoice::ReuseOrLaunch`]).
        policy: AppsLaunchPolicyChoice,
        /// Permit explicit loopback target addresses for local testing.
        allow_loopback: bool,
        /// Run in portable ephemeral mode without writing local state.
        portable: bool,
    },
    /// Emit the runtime [`quickmote_apps::contracts::HostCapabilityMatrix`] for the current host OS.
    Capabilities,
    /// Query the real operating-system session lock state via `HostLockStateMonitor`.
    LockState,
    /// List saved portable workspace definitions from `workspaces.json`.
    Workspaces,
}

/// Parsed options for the `apps` Seamless Apps subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppsCliConfig {
    /// Optional explicit Quickmote configuration directory overriding defaults.
    pub config_dir: Option<PathBuf>,
    /// Selected Seamless Apps action.
    pub action: AppsAction,
    /// Output serialization format (default: [`OutputFormat::Text`]).
    pub output_format: OutputFormat,
}

/// Session scope kind evaluated by `quickmote-cli access check --kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessCheckKind {
    /// Full remote desktop session.
    Desktop,
    /// Seamless Apps catalog browsing.
    AppsCatalog,
    /// Seamless App window session.
    AppWindow,
    /// Selected-Apps allowlisted application session.
    SelectedApp,
}

impl AccessCheckKind {
    /// Returns the canonical lowercase CLI identifier for this access check kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::AppsCatalog => "apps-catalog",
            Self::AppWindow => "app-window",
            Self::SelectedApp => "selected-app",
        }
    }

    /// Converts this CLI kind into a [`RequestedSessionKind`].
    #[must_use]
    pub const fn to_requested_session_kind(self) -> RequestedSessionKind {
        match self {
            Self::Desktop => RequestedSessionKind::Desktop,
            Self::AppsCatalog => RequestedSessionKind::AppsCatalog,
            Self::AppWindow => RequestedSessionKind::AppWindow,
            Self::SelectedApp => RequestedSessionKind::SelectedApp,
        }
    }
}

/// Operation requested under the `access` v2 Access Policy subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessAction {
    /// List persisted v2 access policies (optionally filtered to one device).
    List {
        /// Optional device identifier filter.
        device_id: Option<String>,
    },
    /// Update a paired device's v2 preset and rollback-safe legacy trust permissions.
    SetPreset {
        /// Target paired device identifier.
        device_id: String,
        /// Selected permission preset.
        preset: PermissionPreset,
        /// Explicitly allowlisted application identifiers (for `selected-apps`).
        allowed_app_ids: Vec<String>,
        /// Optional explicit role override.
        role: Option<Role>,
    },
    /// Evaluate v2 authorization for a device and requested session kind.
    Check {
        /// Target paired device identifier.
        device_id: String,
        /// Requested session kind to authorize.
        kind: AccessCheckKind,
        /// Optional application identifier for `app-window` / `selected-app` checks.
        app_id: Option<String>,
    },
    /// Immediately block a device and bump live policy generation.
    Block {
        /// Target device identifier.
        device_id: String,
    },
    /// Unpair a device across both v2 policy and trust stores and bump live policy generation.
    Unpair {
        /// Target device identifier.
        device_id: String,
    },
    /// Immediately revoke every device enrolled under a person and bump live policy generation.
    RevokePerson {
        /// Target canonical person identifier.
        person_id: String,
    },
}

/// Parsed options for the `access` v2 Access Policy subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessCliConfig {
    /// Optional explicit Quickmote configuration directory overriding defaults.
    pub config_dir: Option<PathBuf>,
    /// Selected v2 access policy action.
    pub action: AccessAction,
    /// Output serialization format (default: [`OutputFormat::Text`]).
    pub output_format: OutputFormat,
}

/// Parsed top-level CLI action for `quickmote-cli`.
#[derive(Debug, Clone, PartialEq)]
pub enum CliAction {
    /// Print usage help and exit with status `0`.
    Help,
    /// Print version string and exit with status `0`.
    Version,
    /// Run a Quickmote QUIC video streaming host.
    Host(HostCliConfig),
    /// Connect as a Quickmote QUIC video client and present frames.
    Client(ClientCliConfig),
    /// Run an end-to-end local QUIC loopback capture -> encode -> transport -> decode -> render benchmark.
    LoopbackBench(LoopbackBenchConfig),
    /// Run a real-clock click-to-display latency benchmark over QUIC loopback or against a live remote host.
    ClickLatencyBench(ClickLatencyBenchConfig),
    /// Run the Milestone M4 isolated 4-scenario benchmark matrix over Quinn QUIC loopback.
    M4MatrixBench(M4MatrixBenchConfig),
    /// Print a RustDesk measurement template or compare Quickmote vs RustDesk measurements.
    CompareRustDesk(CompareRustDeskConfig),
    /// Run the Milestone M5 macOS host capture, input, QUIC loopback, and 5-state feasibility audit.
    VerifyMacOs(VerifyMacOsConfig),
    /// Manage and list paired, favorite, and Tailscale-discovered devices.
    Devices(DevicesCliConfig),
    /// Generate or redeem a single-use host pairing code and QR payload URI.
    Pair(PairCliConfig),
    /// Connect to a paired device or direct address with automatic reconnection.
    Connect(ConnectCliConfig),
    /// Display local device identity, trust/session counts, and sanitized Tailscale reachability.
    Status(StatusCliConfig),
    /// End an active recorded Quickmote session (requires a target if multiple are active).
    Disconnect(DisconnectCliConfig),
    /// Display sanitized local diagnostics (platform, codecs, Tailscale, RSS, binary size).
    Diagnostics(DiagnosticsCliConfig),
    /// Check a paired device and report Wake-on-LAN post-MVP 0.3 availability.
    Wake(WakeCliConfig),
    /// Run live Milestone M6 end-to-end MVP verification over Quinn QUIC loopback.
    VerifyMvp(VerifyMvpConfig),
    /// Manage Seamless Apps catalog, windows, launch plans, capabilities, lock state, and workspaces.
    Apps(AppsCliConfig),
    /// Manage v2 per-device access presets, authorization checks, blocking, unpairing, and person revocation.
    Access(AccessCliConfig),
}

/// Returns formatted CLI help text.
#[must_use]
pub fn help_text() -> &'static str {
    "quickmote-cli - Quickmote QUIC video host streamer, macOS viewer bridge, input control, and latency benchmarks\n\
\n\
USAGE:\n\
    quickmote-cli <SUBCOMMAND> [OPTIONS]\n\
\n\
SUBCOMMANDS:\n\
    host                 Start a QUIC H.264 video streaming host with optional M3 remote input injection\n\
    client               Connect to a Quickmote QUIC host and decode/render video with optional M3 input\n\
    loopback-bench       Run an in-process QUIC loopback video benchmark\n\
    click-latency-bench  Measure real-clock click-to-display latency over QUIC loopback or a live remote host\n\
    m4-matrix-bench      Run the M4 isolated 4-scenario benchmark matrix (clean, loss, bandwidth, bulk)\n\
    compare-rustdesk     Emit a RustDesk measurement template or compare Quickmote vs RustDesk JSON reports\n\
    verify-macos         Run the M5 macOS host ScreenCaptureKit, CGEvent, QUIC loopback, and 5-state audit\n\
    devices              List, search, add, update permissions/favorites, or revoke paired devices\n\
    pair                 Generate a single-use 5-minute pairing code/QR URI or redeem a pending code\n\
    connect <target>     Connect to a paired device or ip:port with automatic 2-minute reconnection\n\
    status               Show local fingerprint, storage mode, paired/session counts, and Tailscale status\n\
    disconnect [target]  End an active session (target required when multiple sessions are active)\n\
    diagnostics          Show sanitized platform, codec, Tailscale, process RSS, and binary size diagnostics\n\
    wake <target>        Check target device and report Wake-on-LAN status (planned post-MVP 0.3)\n\
    verify-mvp           Run live Milestone M6 end-to-end MVP verification over QUIC loopback\n\
    apps                 Inspect Seamless Apps catalog, windows, capabilities, lock-state, workspaces, or launch plans\n\
    access               Manage v2 access presets, check authorization, block/unpair devices, or revoke people\n\
\n\
HOST OPTIONS:\n\
    --bind <ip:port>                                 Bind address (Tailscale IP, or loopback with --allow-loopback)\n\
    --allow-loopback                                 Permit loopback bind addresses for local testing\n\
    --source <auto|synthetic|wayland|macos>          Capture source (default: auto)\n\
    --wayland-backend <auto|mutter|portal>           Wayland D-Bus backend (default: auto)\n\
    --unattended                                     Require zero-picker capture on Wayland\n\
    --portal-source <monitor|virtual>                Wayland ScreenCast source type (default: monitor)\n\
    --encoder <auto|vaapi|nvenc|videotoolbox|x264|fake>  Encoder backend (default: auto)\n\
    --width <u32>                                    Frame width (default: 1280; macOS host defaults to native up to 3840x2160)\n\
    --height <u32>                                   Frame height (default: 720; macOS host defaults to native up to 3840x2160)\n\
    --display <u32>                                  Explicit macOS CGDirectDisplayID to capture and inject input on\n\
    --fps <u32>                                      Target FPS (default: 60)\n\
    --bitrate-kbps <u32>                             Target bitrate in kbps (default: 12000)\n\
    --quality-profile <auto|coding|balanced|ultra-low-latency|max-quality>  Streaming quality profile (default: auto)\n\
    --resolution-scale <auto|native|75|50>           Capture resolution scaling policy (default: auto)\n\
    --frames <u64>                                   Max frames to send (default: 0 = until disconnect)\n\
    --pace-realtime                                  Pace synthetic capture at target FPS\n\
    --input <auto|wayland|macos|fake|none>           Remote input injector (default: auto)\n\
    --input-backend <auto|mutter|portal>             Wayland RemoteDesktop D-Bus backend (default: auto)\n\
    --cursor <local|embedded>                        Cursor mode: local (0ms client cursor, default) or embedded (host video cursor)\n\
    --app-input-mode <background|foreground>         macOS Seamless App input: background (keep Mac cursor free, default) or foreground (hover & focus)\n\
    --idle-timeout-secs <u64>                        QUIC idle disconnect timeout in seconds (0 = unlimited, default: 120)\n\
    --text | --json                                  Output format (default: --text)\n\
\n\
CLIENT OPTIONS:\n\
    --connect <ip:port>                              Host QUIC socket address to connect to\n\
    --allow-loopback                                 Permit loopback target addresses for local testing\n\
    --fingerprint <hex>                              Pinned server TLS SHA-256 fingerprint (colon or plain hex)\n\
    --decoder <auto|videotoolbox|software|fake>      Decoder backend (default: auto)\n\
    --render <headless|macos-window|linux-window>    Presentation sink (default: headless)\n\
    --viewer-bin <path>                              Explicit path to QuickmoteViewer binary or Linux GTK4 script\n\
    --lang <en|pl>                                   Viewer UI language (default: en)\n\
    --max-frames <u64>                               Stop after N rendered frames (default: 0 = until stream ends)\n\
    --preferred-width <u32>                          Preferred stream width in pixels (default: 0 = unspecified)\n\
    --preferred-height <u32>                         Preferred stream height in pixels (default: 0 = unspecified)\n\
    --input | --no-input                             Enable or disable M3 remote input forwarding (default: --input)\n\
    --input-mode <auto-translate|physical>           Keyboard mapping mode (default: auto-translate)\n\
    --idle-timeout-secs <u64>                        QUIC idle disconnect timeout in seconds (0 = unlimited, default: 120)\n\
    --text | --json                                  Output format (default: --text)\n\
\n\
LOOPBACK-BENCH OPTIONS:\n\
    --width <u32>                                    Frame width (default: 640)\n\
    --height <u32>                                   Frame height (default: 360)\n\
    --fps <u32>                                      Target FPS (default: 60)\n\
    --bitrate-kbps <u32>                             Target bitrate in kbps (default: 4000)\n\
    --frames <u64>                                   Frames to stream (default: 30)\n\
    --encoder <auto|vaapi|nvenc|videotoolbox|x264|fake>  Encoder backend (default: auto)\n\
    --decoder <auto|videotoolbox|software|fake>      Decoder backend (default: auto)\n\
    --pace-realtime                                  Pace synthetic capture at target FPS\n\
    --text | --json                                  Output format (default: --text)\n\
\n\
CLICK-LATENCY-BENCH OPTIONS:\n\
    --width <u32>                                    Frame width (default: 1280)\n\
    --height <u32>                                   Frame height (default: 720)\n\
    --fps <u32>                                      Target FPS (default: 60)\n\
    --clicks <u32>                                   Number of click latency probes (default: 20)\n\
    --encoder <auto|vaapi|nvenc|videotoolbox|x264|fake>  Encoder backend for loopback (default: auto)\n\
    --decoder <auto|videotoolbox|software|fake>      Decoder backend (default: auto)\n\
    --bitrate-kbps <u32>                             Target bitrate in kbps (default: 6000)\n\
    --timeout-ms <u64>                               Per-click detection timeout in ms (default: 1000)\n\
    --color-threshold <f64>                          Euclidean RGB change threshold (default: 80.0)\n\
    --pace-realtime                                  Pace synthetic capture at target FPS\n\
    --connect <ip:port>                              Connect to a live remote host running click-latency-target.py\n\
    --fingerprint <hex>                              Pinned TLS SHA-256 fingerprint (required with --connect)\n\
    --allow-loopback                                 Permit loopback target address with --connect\n\
    --text | --json                                  Output format (default: --text)\n\
\n\
M4-MATRIX-BENCH OPTIONS:\n\
    --width <u32>                                    Frame width (default: 1280)\n\
    --height <u32>                                   Frame height (default: 720)\n\
    --fps <u32>                                      Target FPS (default: 60)\n\
    --clicks <u32>                                   Click latency probes in clean baseline (default: 10)\n\
    --encoder <auto|vaapi|nvenc|videotoolbox|x264|fake>  Encoder backend (default: auto)\n\
    --decoder <auto|videotoolbox|software|fake>      Decoder backend (default: auto)\n\
    --bitrate-kbps <u32>                             Initial target bitrate in kbps (default: 6000)\n\
    --loss-pct <f64>                                 Isolated stochastic packet-loss percent (default: 3.0)\n\
    --bandwidth-kbps <u32>                           Isolated egress bandwidth cap in kbps (default: 2500)\n\
    --pace-realtime                                  Pace synthetic capture at target FPS\n\
    --text | --json                                  Output format (default: --text)\n\
\n\
COMPARE-RUSTDESK OPTIONS:\n\
    --template                                       Print a ready-to-fill RustDeskMeasurement JSON template\n\
    --quickmote <path>                               Path to Quickmote click-latency or m4-matrix JSON report\n\
    --rustdesk <path>                                Path to RustDeskMeasurement JSON report\n\
    --text | --json                                  Output format (default: --text)\n\
\n\
VERIFY-MACOS OPTIONS:\n\
    --width <u32>                                    Capture and loopback width (default: 1280)\n\
    --height <u32>                                   Capture and loopback height (default: 720)\n\
    --fps <u32>                                      Target FPS (default: 60)\n\
    --frames <u64>                                   Live ScreenCaptureKit frames to encode (default: 30)\n\
    --clicks <u32>                                   QUIC loopback click latency probes (default: 10)\n\
    --bitrate-kbps <u32>                             Target encoding bitrate in kbps (default: 6000)\n\
    --pace-realtime                                  Pace synthetic loopback capture at target FPS\n\
    --capture-bin <path>                             Explicit path to QuickmoteMacCapture executable\n\
    --text | --json                                  Output format (default: --text)\n\
\n\
MVP CLI OPTIONS (`devices`, `pair`, `connect`, `status`, `disconnect`, `diagnostics`, `wake`, `verify-mvp`):\n\
    --config-dir <dir>                               Override Quickmote configuration directory\n\
    --portable                                       Ephemeral portable mode (zero files persisted)\n\
    --require-approval                              Generate a locked host invitation (pair)\n\
    --approve-stdin                                 Activate the matching locked invitation (pair)\n\
    --pair-code-stdin                                Pair a portable client and stream using one identity\n\
    --remember-pairing                               Persist credentials when using --portable connect\n\
    --reconnect-window-secs <u64>                    Auto-reconnection window in seconds (default: 120)\n\
    --preferred-width <u32>                          Preferred stream width in pixels for connect (default: 0 = unspecified)\n\
    --preferred-height <u32>                         Preferred stream height in pixels for connect (default: 0 = unspecified)\n\
    --text | --json                                  Output format (default: --text)\n\
\n\
SEAMLESS APPS & ACCESS OPTIONS (`apps`, `access`):\n\
    apps catalog [target] [--search <q>] [--no-running] [--allow-loopback] [--config-dir <dir>] [--json|--text]\n\
    apps windows [target] [--allow-loopback] [--config-dir <dir>] [--json|--text]\n\
    apps launch <target> --app <id> [--render <sink>] [--lang <en|pl>] [--input-mode <mode>] [--project <id>] [--policy <p>]\n\
    apps capabilities [--json|--text]\n\
    apps lock-state [--json|--text]\n\
    apps workspaces [--config-dir <dir>] [--json|--text]\n\
    access list [--device <id>] [--config-dir <dir>] [--json|--text]\n\
    access set-preset --device <id> --preset <my-devices|desktop-only|apps-only|selected-apps|view-only|custom> [--app <id>...]\n\
    access check --device <id> --kind <desktop|apps-catalog|app-window|selected-app> [--app <id>]\n\
    access block --device <id> | access unpair --device <id> | access revoke-person --person <person_id>\n\
\n\
GLOBAL OPTIONS:\n\
    -h, --help                                       Print help information and exit\n\
    -V, --version                                    Print version information and exit\n"
}

/// Returns formatted CLI version line.
#[must_use]
pub fn version_text() -> String {
    format!("quickmote-cli {}", env!("CARGO_PKG_VERSION"))
}

/// Parses command-line arguments (excluding `argv[0]`).
///
/// # Errors
///
/// Returns [`M2Error::Cli`] if the subcommand is missing/unknown or any option is invalid,
/// missing a required value, or mutually exclusive with another option.
pub fn parse_args(args: &[String]) -> Result<CliAction, M2Error> {
    let Some(first) = args.first().map(String::as_str) else {
        return Err(M2Error::Cli(
            "missing subcommand (`host`, `client`, `loopback-bench`, `click-latency-bench`, `m4-matrix-bench`, `compare-rustdesk`, `verify-macos`, `devices`, `pair`, `connect`, `status`, `disconnect`, `diagnostics`, `wake`, or `verify-mvp`; run with `--help`)"
                .to_string(),
        ));
    };

    match first {
        "-h" | "--help" => Ok(CliAction::Help),
        "-V" | "--version" => Ok(CliAction::Version),
        "host" => parse_host_args(&args[1..]),
        "client" => parse_client_args(&args[1..]),
        "loopback-bench" => parse_loopback_bench_args(&args[1..]),
        "click-latency-bench" => parse_click_latency_bench_args(&args[1..]),
        "m4-matrix-bench" => parse_m4_matrix_bench_args(&args[1..]),
        "compare-rustdesk" => parse_compare_rustdesk_args(&args[1..]),
        "verify-macos" => parse_verify_macos_args(&args[1..]),
        "devices" => parse_devices_args(&args[1..]),
        "pair" => parse_pair_args(&args[1..]),
        "connect" => parse_connect_args(&args[1..]),
        "status" => parse_status_args(&args[1..]),
        "disconnect" => parse_disconnect_args(&args[1..]),
        "diagnostics" => parse_diagnostics_args(&args[1..]),
        "wake" => parse_wake_args(&args[1..]),
        "verify-mvp" => parse_verify_mvp_args(&args[1..]),
        "apps" => parse_apps_args(&args[1..]),
        "access" => parse_access_args(&args[1..]),
        unknown => Err(M2Error::Cli(format!(
            "unrecognized subcommand `{unknown}` (expected `host`, `client`, `loopback-bench`, `click-latency-bench`, `m4-matrix-bench`, `compare-rustdesk`, `verify-macos`, `devices`, `pair`, `connect`, `status`, `disconnect`, `diagnostics`, `wake`, `verify-mvp`, `apps`, or `access`; run with `--help`)"
        ))),
    }
}

fn parse_host_args(args: &[String]) -> Result<CliAction, M2Error> {
    let mut bind: Option<SocketAddr> = None;
    let mut allow_loopback = false;
    let mut source = HostSourceChoice::Auto;
    let mut wayland_backend = WaylandBackendChoice::Auto;
    let mut unattended = false;
    let mut portal_source = PortalSourceChoice::Monitor;
    let mut profile = DEFAULT_PORTAL_PROFILE.to_string();
    let mut encoder = EncoderChoice::Auto;
    let mut width = 1280u32;
    let mut height = 720u32;
    let mut explicit_dimensions = false;
    let mut display_id: Option<u32> = None;
    let mut fps = 60u32;
    let mut bitrate_kbps = 12_000u32;
    let mut explicit_bitrate = false;
    let mut quality_profile = QualityProfile::Auto;
    let mut resolution_scale = ResolutionScaleChoice::Auto;
    let mut frames = 0u64;
    let mut pace_realtime = false;
    let mut input = InputInjectorChoice::Auto;
    let mut input_backend = InputBackendChoice::Auto;
    let mut cursor = CursorModeChoice::Local;
    let mut app_input_mode = AppInputModeChoice::Background;
    let mut idle_timeout_secs = DEFAULT_MAX_IDLE_TIMEOUT.as_secs();
    let mut config_dir: Option<PathBuf> = None;
    let mut require_trust = false;
    let mut serve = false;
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--bind" => {
                let val = next_value(args, &mut idx, "--bind")?;
                bind = Some(parse_socket_addr(val, "--bind")?);
            }
            "--allow-loopback" => allow_loopback = true,
            "--source" => {
                let val = next_value(args, &mut idx, "--source")?;
                source = match val {
                    "auto" => HostSourceChoice::Auto,
                    "synthetic" => HostSourceChoice::Synthetic,
                    "wayland" => HostSourceChoice::Wayland,
                    "macos" => HostSourceChoice::MacOs,
                    other => {
                        return Err(M2Error::Cli(format!(
                            "invalid `--source` value `{other}` (expected auto|synthetic|wayland|macos)"
                        )));
                    }
                };
            }
            "--wayland-backend" => {
                let val = next_value(args, &mut idx, "--wayland-backend")?;
                wayland_backend = match val {
                    "auto" => WaylandBackendChoice::Auto,
                    "mutter" => WaylandBackendChoice::Mutter,
                    "portal" => WaylandBackendChoice::Portal,
                    other => {
                        return Err(M2Error::Cli(format!(
                            "invalid `--wayland-backend` value `{other}` (expected auto|mutter|portal)"
                        )));
                    }
                };
            }
            "--unattended" => unattended = true,
            "--portal-source" => {
                let val = next_value(args, &mut idx, "--portal-source")?;
                portal_source = match val {
                    "monitor" => PortalSourceChoice::Monitor,
                    "virtual" => PortalSourceChoice::Virtual,
                    other => {
                        return Err(M2Error::Cli(format!(
                            "invalid `--portal-source` value `{other}` (expected monitor|virtual)"
                        )));
                    }
                };
            }
            "--profile" => {
                let val = next_value(args, &mut idx, "--profile")?;
                if val.trim().is_empty() {
                    return Err(M2Error::Cli("`--profile` must not be empty".to_string()));
                }
                profile = val.to_string();
            }
            "--encoder" => {
                let val = next_value(args, &mut idx, "--encoder")?;
                encoder = parse_encoder_choice(val)?;
            }
            "--width" => {
                let val = next_value(args, &mut idx, "--width")?;
                width = parse_positive_u32(val, "--width")?;
                explicit_dimensions = true;
            }
            "--height" => {
                let val = next_value(args, &mut idx, "--height")?;
                height = parse_positive_u32(val, "--height")?;
                explicit_dimensions = true;
            }
            "--display" => {
                let val = next_value(args, &mut idx, "--display")?;
                display_id = Some(parse_positive_u32(val, "--display")?);
            }
            "--fps" => {
                let val = next_value(args, &mut idx, "--fps")?;
                fps = parse_positive_u32(val, "--fps")?;
            }
            "--bitrate-kbps" => {
                let val = next_value(args, &mut idx, "--bitrate-kbps")?;
                bitrate_kbps = parse_positive_u32(val, "--bitrate-kbps")?;
                explicit_bitrate = true;
            }
            "--quality-profile" => {
                let val = next_value(args, &mut idx, "--quality-profile")?;
                quality_profile = QualityProfile::parse_str(val).ok_or_else(|| {
                    M2Error::Cli(format!(
                        "invalid `--quality-profile` value `{val}` (expected auto|coding|balanced|ultra-low-latency|max-quality)"
                    ))
                })?;
            }
            "--resolution-scale" => {
                let val = next_value(args, &mut idx, "--resolution-scale")?;
                resolution_scale = match val.to_ascii_lowercase().as_str() {
                    "auto" => ResolutionScaleChoice::Auto,
                    "native" => ResolutionScaleChoice::Native,
                    "75" => ResolutionScaleChoice::Scale75,
                    "50" => ResolutionScaleChoice::Scale50,
                    other => {
                        return Err(M2Error::Cli(format!(
                            "invalid `--resolution-scale` value `{other}` (expected auto|native|75|50)"
                        )));
                    }
                };
            }
            "--frames" => {
                let val = next_value(args, &mut idx, "--frames")?;
                frames = parse_u64(val, "--frames")?;
            }
            "--pace-realtime" => pace_realtime = true,
            "--input" => {
                let val = next_value(args, &mut idx, "--input")?;
                input = match val {
                    "auto" => InputInjectorChoice::Auto,
                    "wayland" => InputInjectorChoice::Wayland,
                    "macos" => InputInjectorChoice::MacOs,
                    "fake" => InputInjectorChoice::Fake,
                    "none" => InputInjectorChoice::None,
                    other => {
                        return Err(M2Error::Cli(format!(
                            "invalid `--input` value `{other}` (expected auto|wayland|macos|fake|none)"
                        )));
                    }
                };
            }
            "--input-backend" => {
                let val = next_value(args, &mut idx, "--input-backend")?;
                input_backend = match val {
                    "auto" => InputBackendChoice::Auto,
                    "mutter" => InputBackendChoice::Mutter,
                    "portal" => InputBackendChoice::Portal,
                    other => {
                        return Err(M2Error::Cli(format!(
                            "invalid `--input-backend` value `{other}` (expected auto|mutter|portal)"
                        )));
                    }
                };
            }
            "--cursor" => {
                let val = next_value(args, &mut idx, "--cursor")?;
                cursor = match val {
                    "local" => CursorModeChoice::Local,
                    "embedded" => CursorModeChoice::Embedded,
                    other => {
                        return Err(M2Error::Cli(format!(
                            "invalid `--cursor` value `{other}` (expected local|embedded)"
                        )));
                    }
                };
            }
            "--app-input-mode" => {
                let val = next_value(args, &mut idx, "--app-input-mode")?;
                app_input_mode = match val {
                    "background" => AppInputModeChoice::Background,
                    "foreground" => AppInputModeChoice::Foreground,
                    other => {
                        return Err(M2Error::Cli(format!(
                            "invalid `--app-input-mode` value `{other}` (expected background|foreground)"
                        )));
                    }
                };
            }
            "--idle-timeout-secs" => {
                let val = next_value(args, &mut idx, "--idle-timeout-secs")?;
                idle_timeout_secs = parse_u64(val, "--idle-timeout-secs")?;
            }
            "--config-dir" => {
                let val = next_value(args, &mut idx, "--config-dir")?;
                config_dir = Some(parse_non_empty_path(val, "--config-dir")?);
                require_trust = true;
            }
            "--require-trust" => require_trust = true,
            "--serve" => serve = true,
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            unknown => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{unknown}` for `host` (run with `--help`)"
                )));
            }
        }
        idx += 1;
    }

    let bind = bind.ok_or_else(|| {
        M2Error::Cli("`host` requires `--bind <ip:port>` (run with `--help`)".to_string())
    })?;

    Ok(CliAction::Host(HostCliConfig {
        bind,
        allow_loopback,
        source,
        wayland_backend,
        unattended,
        portal_source,
        profile,
        encoder,
        width,
        height,
        explicit_dimensions,
        display_id,
        fps,
        bitrate_kbps,
        explicit_bitrate,
        quality_profile,
        resolution_scale,
        frames,
        pace_realtime,
        input,
        input_backend,
        cursor,
        app_input_mode,
        idle_timeout_secs,
        config_dir,
        require_trust,
        serve,
        output_format: selected_format.unwrap_or(OutputFormat::Text),
    }))
}

fn parse_client_args(args: &[String]) -> Result<CliAction, M2Error> {
    let mut connect: Option<SocketAddr> = None;
    let mut allow_loopback = false;
    let mut fingerprint: Option<CertificateFingerprint> = None;
    let mut decoder = DecoderChoice::Auto;
    let mut render = RenderSinkChoice::Headless;
    let mut viewer_bin: Option<PathBuf> = None;
    let mut lang = ViewerLang::En;
    let mut max_frames = 0u64;
    let mut preferred_width = 0u32;
    let mut preferred_height = 0u32;
    let mut selected_input: Option<bool> = None;
    let mut input_mode = InputModeChoice::AutoTranslate;
    let mut idle_timeout_secs = DEFAULT_MAX_IDLE_TIMEOUT.as_secs();
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--connect" => {
                let val = next_value(args, &mut idx, "--connect")?;
                connect = Some(parse_socket_addr(val, "--connect")?);
            }
            "--allow-loopback" => allow_loopback = true,
            "--fingerprint" => {
                let val = next_value(args, &mut idx, "--fingerprint")?;
                let parsed = CertificateFingerprint::parse_hex(val)
                    .map_err(|err| M2Error::Cli(format!("invalid `--fingerprint` value: {err}")))?;
                fingerprint = Some(parsed);
            }
            "--decoder" => {
                let val = next_value(args, &mut idx, "--decoder")?;
                decoder = parse_decoder_choice(val)?;
            }
            "--render" => {
                let val = next_value(args, &mut idx, "--render")?;
                render = match val {
                    "headless" => RenderSinkChoice::Headless,
                    "macos-window" => RenderSinkChoice::MacOsWindow,
                    "linux-window" => RenderSinkChoice::LinuxWindow,
                    "stdio-pipe" => RenderSinkChoice::StdioPipe,
                    other => {
                        return Err(M2Error::Cli(format!(
                            "invalid `--render` value `{other}` (expected headless|macos-window|linux-window|stdio-pipe)"
                        )));
                    }
                };
            }
            "--viewer-bin" => {
                let val = next_value(args, &mut idx, "--viewer-bin")?;
                if val.trim().is_empty() {
                    return Err(M2Error::Cli(
                        "`--viewer-bin` path must not be empty".to_string(),
                    ));
                }
                viewer_bin = Some(PathBuf::from(val));
            }
            "--lang" => {
                let val = next_value(args, &mut idx, "--lang")?;
                lang = match val.to_ascii_lowercase().as_str() {
                    "en" => ViewerLang::En,
                    "pl" => ViewerLang::Pl,
                    other => {
                        return Err(M2Error::Cli(format!(
                            "invalid `--lang` value `{other}` (expected en|pl)"
                        )));
                    }
                };
            }
            "--max-frames" => {
                let val = next_value(args, &mut idx, "--max-frames")?;
                max_frames = parse_u64(val, "--max-frames")?;
            }
            "--preferred-width" => {
                let val = next_value(args, &mut idx, "--preferred-width")?;
                preferred_width = parse_u32(val, "--preferred-width")?;
            }
            "--preferred-height" => {
                let val = next_value(args, &mut idx, "--preferred-height")?;
                preferred_height = parse_u32(val, "--preferred-height")?;
            }
            "--input" => select_bool_flag(&mut selected_input, true, "--input", "--no-input")?,
            "--no-input" => select_bool_flag(&mut selected_input, false, "--input", "--no-input")?,
            "--input-mode" => {
                let val = next_value(args, &mut idx, "--input-mode")?;
                input_mode = match val {
                    "auto-translate" => InputModeChoice::AutoTranslate,
                    "physical" => InputModeChoice::Physical,
                    other => {
                        return Err(M2Error::Cli(format!(
                            "invalid `--input-mode` value `{other}` (expected auto-translate|physical)"
                        )));
                    }
                };
            }
            "--idle-timeout-secs" => {
                let val = next_value(args, &mut idx, "--idle-timeout-secs")?;
                idle_timeout_secs = parse_u64(val, "--idle-timeout-secs")?;
            }
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            unknown => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{unknown}` for `client` (run with `--help`)"
                )));
            }
        }
        idx += 1;
    }

    let connect = connect.ok_or_else(|| {
        M2Error::Cli("`client` requires `--connect <ip:port>` (run with `--help`)".to_string())
    })?;
    if (preferred_width == 0) != (preferred_height == 0) {
        return Err(M2Error::Cli(
            "`--preferred-width` and `--preferred-height` must both be positive or both be 0"
                .to_string(),
        ));
    }

    Ok(CliAction::Client(ClientCliConfig {
        connect,
        allow_loopback,
        fingerprint,
        decoder,
        render,
        viewer_bin,
        lang,
        max_frames,
        preferred_width,
        preferred_height,
        enable_input: selected_input.unwrap_or(true),
        input_mode,
        idle_timeout_secs,
        output_format: selected_format.unwrap_or(OutputFormat::Text),
    }))
}

fn parse_loopback_bench_args(args: &[String]) -> Result<CliAction, M2Error> {
    let mut cfg = LoopbackBenchConfig::default();
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--width" => {
                let val = next_value(args, &mut idx, "--width")?;
                cfg.width = parse_positive_u32(val, "--width")?;
            }
            "--height" => {
                let val = next_value(args, &mut idx, "--height")?;
                cfg.height = parse_positive_u32(val, "--height")?;
            }
            "--fps" => {
                let val = next_value(args, &mut idx, "--fps")?;
                cfg.fps = parse_positive_u32(val, "--fps")?;
            }
            "--bitrate-kbps" => {
                let val = next_value(args, &mut idx, "--bitrate-kbps")?;
                cfg.bitrate_kbps = parse_positive_u32(val, "--bitrate-kbps")?;
            }
            "--frames" => {
                let val = next_value(args, &mut idx, "--frames")?;
                cfg.frames = parse_positive_u64(val, "--frames")?;
            }
            "--encoder" => {
                let val = next_value(args, &mut idx, "--encoder")?;
                cfg.encoder = parse_encoder_choice(val)?;
            }
            "--decoder" => {
                let val = next_value(args, &mut idx, "--decoder")?;
                cfg.decoder = parse_decoder_choice(val)?;
            }
            "--pace-realtime" => cfg.pace_realtime = true,
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            unknown => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{unknown}` for `loopback-bench` (run with `--help`)"
                )));
            }
        }
        idx += 1;
    }

    cfg.output_format = selected_format.unwrap_or(OutputFormat::Text);
    Ok(CliAction::LoopbackBench(cfg))
}

fn parse_click_latency_bench_args(args: &[String]) -> Result<CliAction, M2Error> {
    let mut cfg = ClickLatencyBenchConfig::default();
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--width" => {
                let val = next_value(args, &mut idx, "--width")?;
                cfg.width = parse_positive_u32(val, "--width")?;
            }
            "--height" => {
                let val = next_value(args, &mut idx, "--height")?;
                cfg.height = parse_positive_u32(val, "--height")?;
            }
            "--fps" => {
                let val = next_value(args, &mut idx, "--fps")?;
                cfg.fps = parse_positive_u32(val, "--fps")?;
            }
            "--clicks" => {
                let val = next_value(args, &mut idx, "--clicks")?;
                cfg.clicks = parse_positive_u32(val, "--clicks")?;
            }
            "--encoder" => {
                let val = next_value(args, &mut idx, "--encoder")?;
                cfg.encoder = parse_encoder_choice(val)?;
            }
            "--decoder" => {
                let val = next_value(args, &mut idx, "--decoder")?;
                cfg.decoder = parse_decoder_choice(val)?;
            }
            "--bitrate-kbps" => {
                let val = next_value(args, &mut idx, "--bitrate-kbps")?;
                cfg.bitrate_kbps = parse_positive_u32(val, "--bitrate-kbps")?;
            }
            "--timeout-ms" => {
                let val = next_value(args, &mut idx, "--timeout-ms")?;
                cfg.timeout_ms = parse_positive_u64(val, "--timeout-ms")?;
            }
            "--color-threshold" => {
                let val = next_value(args, &mut idx, "--color-threshold")?;
                cfg.color_threshold = parse_positive_f64(val, "--color-threshold")?;
            }
            "--pace-realtime" => cfg.pace_realtime = true,
            "--connect" => {
                let val = next_value(args, &mut idx, "--connect")?;
                cfg.connect = Some(parse_socket_addr(val, "--connect")?);
            }
            "--fingerprint" => {
                let val = next_value(args, &mut idx, "--fingerprint")?;
                let parsed = CertificateFingerprint::parse_hex(val)
                    .map_err(|err| M2Error::Cli(format!("invalid `--fingerprint` value: {err}")))?;
                cfg.fingerprint = Some(parsed);
            }
            "--allow-loopback" => cfg.allow_loopback = true,
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            unknown => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{unknown}` for `click-latency-bench` (run with `--help`)"
                )));
            }
        }
        idx += 1;
    }

    if cfg.connect.is_some() && cfg.fingerprint.is_none() {
        return Err(M2Error::Cli(
            "`click-latency-bench` with `--connect <ip:port>` requires `--fingerprint <sha256>`"
                .to_string(),
        ));
    }

    cfg.output_format = selected_format.unwrap_or(OutputFormat::Text);
    Ok(CliAction::ClickLatencyBench(cfg))
}

fn parse_m4_matrix_bench_args(args: &[String]) -> Result<CliAction, M2Error> {
    let mut cfg = M4MatrixBenchConfig::default();
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--width" => {
                let val = next_value(args, &mut idx, "--width")?;
                cfg.width = parse_positive_u32(val, "--width")?;
            }
            "--height" => {
                let val = next_value(args, &mut idx, "--height")?;
                cfg.height = parse_positive_u32(val, "--height")?;
            }
            "--fps" => {
                let val = next_value(args, &mut idx, "--fps")?;
                cfg.fps = parse_positive_u32(val, "--fps")?;
            }
            "--clicks" => {
                let val = next_value(args, &mut idx, "--clicks")?;
                cfg.clicks = parse_positive_u32(val, "--clicks")?;
            }
            "--encoder" => {
                let val = next_value(args, &mut idx, "--encoder")?;
                cfg.encoder = parse_encoder_choice(val)?;
            }
            "--decoder" => {
                let val = next_value(args, &mut idx, "--decoder")?;
                cfg.decoder = parse_decoder_choice(val)?;
            }
            "--bitrate-kbps" => {
                let val = next_value(args, &mut idx, "--bitrate-kbps")?;
                cfg.bitrate_kbps = parse_positive_u32(val, "--bitrate-kbps")?;
            }
            "--loss-pct" => {
                let val = next_value(args, &mut idx, "--loss-pct")?;
                cfg.loss_pct = parse_percent_f64(val, "--loss-pct")?;
            }
            "--bandwidth-kbps" => {
                let val = next_value(args, &mut idx, "--bandwidth-kbps")?;
                cfg.bandwidth_kbps = parse_positive_u32(val, "--bandwidth-kbps")?;
            }
            "--pace-realtime" => cfg.pace_realtime = true,
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            unknown => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{unknown}` for `m4-matrix-bench` (run with `--help`)"
                )));
            }
        }
        idx += 1;
    }

    cfg.output_format = selected_format.unwrap_or(OutputFormat::Text);
    Ok(CliAction::M4MatrixBench(cfg))
}

fn parse_compare_rustdesk_args(args: &[String]) -> Result<CliAction, M2Error> {
    let mut cfg = CompareRustDeskConfig::default();
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--template" => cfg.template = true,
            "--quickmote" => {
                let val = next_value(args, &mut idx, "--quickmote")?;
                if val.trim().is_empty() {
                    return Err(M2Error::Cli(
                        "`--quickmote` path must not be empty".to_string(),
                    ));
                }
                cfg.quickmote_path = Some(PathBuf::from(val));
            }
            "--rustdesk" => {
                let val = next_value(args, &mut idx, "--rustdesk")?;
                if val.trim().is_empty() {
                    return Err(M2Error::Cli(
                        "`--rustdesk` path must not be empty".to_string(),
                    ));
                }
                cfg.rustdesk_path = Some(PathBuf::from(val));
            }
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            unknown => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{unknown}` for `compare-rustdesk` (run with `--help`)"
                )));
            }
        }
        idx += 1;
    }

    if cfg.template {
        if cfg.quickmote_path.is_some() || cfg.rustdesk_path.is_some() {
            return Err(M2Error::Cli(
                "`--template` cannot be combined with `--quickmote` or `--rustdesk`".to_string(),
            ));
        }
    } else if cfg.quickmote_path.is_none() || cfg.rustdesk_path.is_none() {
        return Err(M2Error::Cli(
            "`compare-rustdesk` requires `--template`, or both `--quickmote <path>` and `--rustdesk <path>`"
                .to_string(),
        ));
    }

    cfg.output_format = selected_format.unwrap_or(OutputFormat::Text);
    Ok(CliAction::CompareRustDesk(cfg))
}

fn parse_percent_f64(val: &str, flag: &str) -> Result<f64, M2Error> {
    let parsed = val.parse::<f64>().map_err(|_| {
        M2Error::Cli(format!(
            "invalid floating-point percentage `{val}` for `{flag}`"
        ))
    })?;
    if !parsed.is_finite() || !(0.0..=100.0).contains(&parsed) {
        return Err(M2Error::Cli(format!(
            "`{flag}` must be a finite percentage within 0.0..=100.0"
        )));
    }
    Ok(parsed)
}

fn parse_verify_macos_args(args: &[String]) -> Result<CliAction, M2Error> {
    let mut cfg = VerifyMacOsConfig::default();
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--width" => {
                let val = next_value(args, &mut idx, "--width")?;
                cfg.width = parse_positive_u32(val, "--width")?;
            }
            "--height" => {
                let val = next_value(args, &mut idx, "--height")?;
                cfg.height = parse_positive_u32(val, "--height")?;
            }
            "--fps" => {
                let val = next_value(args, &mut idx, "--fps")?;
                cfg.fps = parse_positive_u32(val, "--fps")?;
            }
            "--frames" => {
                let val = next_value(args, &mut idx, "--frames")?;
                cfg.frames = parse_positive_u64(val, "--frames")?;
            }
            "--clicks" => {
                let val = next_value(args, &mut idx, "--clicks")?;
                cfg.clicks = parse_positive_u32(val, "--clicks")?;
            }
            "--bitrate-kbps" => {
                let val = next_value(args, &mut idx, "--bitrate-kbps")?;
                cfg.bitrate_kbps = parse_positive_u32(val, "--bitrate-kbps")?;
            }
            "--pace-realtime" => cfg.pace_realtime = true,
            "--capture-bin" => {
                let val = next_value(args, &mut idx, "--capture-bin")?;
                if val.trim().is_empty() {
                    return Err(M2Error::Cli(
                        "`--capture-bin` path must not be empty".to_string(),
                    ));
                }
                cfg.capture_bin = Some(PathBuf::from(val));
            }
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            unknown => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{unknown}` for `verify-macos` (run with `--help`)"
                )));
            }
        }
        idx += 1;
    }

    cfg.output_format = selected_format.unwrap_or(OutputFormat::Text);
    Ok(CliAction::VerifyMacOs(cfg))
}

fn parse_devices_args(args: &[String]) -> Result<CliAction, M2Error> {
    let mut config_dir: Option<PathBuf> = None;
    let mut search: Option<String> = None;
    let mut favorites_only = false;
    let mut add_name: Option<String> = None;
    let mut add_addr: Option<String> = None;
    let mut add_fp: Option<DeviceFingerprint> = None;
    let mut add_perms: Option<DevicePermissions> = None;
    let mut add_favorite = false;
    let mut set_perms: Option<(String, DevicePermissions)> = None;
    let mut set_favorite: Option<(String, bool)> = None;
    let mut revoke_id: Option<String> = None;
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--config-dir" => {
                let val = next_value(args, &mut idx, "--config-dir")?;
                config_dir = Some(parse_non_empty_path(val, "--config-dir")?);
            }
            "--search" => {
                let val = next_value(args, &mut idx, "--search")?;
                search = Some(val.to_string());
            }
            "--favorites" => favorites_only = true,
            "--add" => {
                let val = next_value(args, &mut idx, "--add")?;
                if val.trim().is_empty() {
                    return Err(M2Error::Cli("`--add` name must not be empty".to_string()));
                }
                add_name = Some(val.to_string());
            }
            "--addr" => {
                let val = next_value(args, &mut idx, "--addr")?;
                let parsed = parse_socket_addr(val, "--addr")?;
                add_addr = Some(parsed.to_string());
            }
            "--fingerprint" => {
                let val = next_value(args, &mut idx, "--fingerprint")?;
                let parsed = DeviceFingerprint::parse_hex(val)
                    .map_err(|err| M2Error::Cli(format!("invalid `--fingerprint` value: {err}")))?;
                add_fp = Some(parsed);
            }
            "--permissions" => {
                let val = next_value(args, &mut idx, "--permissions")?;
                let parsed = DevicePermissions::parse_list(val)
                    .map_err(|err| M2Error::Cli(format!("invalid `--permissions` value: {err}")))?;
                add_perms = Some(parsed);
            }
            "--favorite" => add_favorite = true,
            "--set-permissions" => {
                let id = next_value(args, &mut idx, "--set-permissions")?.to_string();
                let csv = next_value(args, &mut idx, "--set-permissions")?;
                if id.trim().is_empty() {
                    return Err(M2Error::Cli(
                        "`--set-permissions` device ID must not be empty".to_string(),
                    ));
                }
                let perms = DevicePermissions::parse_list(csv).map_err(|err| {
                    M2Error::Cli(format!("invalid `--set-permissions` list: {err}"))
                })?;
                set_perms = Some((id, perms));
            }
            "--favorite-set" => {
                let id = next_value(args, &mut idx, "--favorite-set")?.to_string();
                let flag = next_value(args, &mut idx, "--favorite-set")?;
                if id.trim().is_empty() {
                    return Err(M2Error::Cli(
                        "`--favorite-set` device ID must not be empty".to_string(),
                    ));
                }
                let value = parse_bool_str(flag, "--favorite-set")?;
                set_favorite = Some((id, value));
            }
            "--revoke" => {
                let id = next_value(args, &mut idx, "--revoke")?;
                if id.trim().is_empty() {
                    return Err(M2Error::Cli(
                        "`--revoke` device ID must not be empty".to_string(),
                    ));
                }
                revoke_id = Some(id.to_string());
            }
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            unknown => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{unknown}` for `devices` (run with `--help`)"
                )));
            }
        }
        idx += 1;
    }

    let mutation_count = usize::from(add_name.is_some())
        + usize::from(set_perms.is_some())
        + usize::from(set_favorite.is_some())
        + usize::from(revoke_id.is_some());
    if mutation_count > 1 {
        return Err(M2Error::Cli(
            "`devices` accepts at most one of `--add`, `--set-permissions`, `--favorite-set`, or `--revoke`"
                .to_string(),
        ));
    }

    if mutation_count > 0 && (search.is_some() || favorites_only) {
        return Err(M2Error::Cli(
            "`--search` and `--favorites` can only be used when listing devices".to_string(),
        ));
    }

    let has_add_only_flags =
        add_addr.is_some() || add_fp.is_some() || add_perms.is_some() || add_favorite;
    let action = if let Some(name) = add_name {
        let addr = add_addr.ok_or_else(|| {
            M2Error::Cli("`devices --add` requires `--addr <ip:port>`".to_string())
        })?;
        let fingerprint = add_fp.ok_or_else(|| {
            M2Error::Cli("`devices --add` requires `--fingerprint <hex>`".to_string())
        })?;
        DevicesAction::Add {
            name,
            addr,
            fingerprint,
            permissions: add_perms.unwrap_or_else(DevicePermissions::mvp_default),
            favorite: add_favorite,
        }
    } else if has_add_only_flags {
        return Err(M2Error::Cli(
            "`--addr`, `--fingerprint`, `--permissions`, and `--favorite` require `--add <name>`"
                .to_string(),
        ));
    } else if let Some((device_id, permissions)) = set_perms {
        DevicesAction::SetPermissions {
            device_id,
            permissions,
        }
    } else if let Some((device_id, favorite)) = set_favorite {
        DevicesAction::SetFavorite {
            device_id,
            favorite,
        }
    } else if let Some(device_id) = revoke_id {
        DevicesAction::Revoke { device_id }
    } else {
        DevicesAction::List {
            search,
            favorites_only,
        }
    };

    Ok(CliAction::Devices(DevicesCliConfig {
        config_dir,
        action,
        output_format: selected_format.unwrap_or(OutputFormat::Text),
    }))
}

fn parse_pair_args(args: &[String]) -> Result<CliAction, M2Error> {
    let mut config_dir: Option<PathBuf> = None;
    let mut name: Option<String> = None;
    let mut addr: Option<String> = None;
    let mut ttl_secs: Option<u64> = None;
    let mut portable = false;
    let mut accept_code: Option<String> = None;
    let mut peer_name: Option<String> = None;
    let mut peer_fp: Option<DeviceFingerprint> = None;
    let mut permissions: Option<DevicePermissions> = None;
    let mut remote_addr: Option<SocketAddr> = None;
    let mut require_approval = false;
    let mut approve = false;
    let mut remote_code: Option<String> = None;
    let mut expected_fp: Option<CertificateFingerprint> = None;
    let mut favorite = false;
    let mut allow_loopback = false;
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--config-dir" => {
                let val = next_value(args, &mut idx, "--config-dir")?;
                config_dir = Some(parse_non_empty_path(val, "--config-dir")?);
            }
            "--name" => {
                let val = next_value(args, &mut idx, "--name")?;
                if val.trim().is_empty() {
                    return Err(M2Error::Cli("`--name` must not be empty".to_string()));
                }
                name = Some(val.to_string());
            }
            "--addr" => {
                let val = next_value(args, &mut idx, "--addr")?;
                if val.trim().is_empty() {
                    return Err(M2Error::Cli("`--addr` must not be empty".to_string()));
                }
                addr = Some(val.to_string());
            }
            "--ttl-secs" => {
                let val = next_value(args, &mut idx, "--ttl-secs")?;
                ttl_secs = Some(parse_positive_u64(val, "--ttl-secs")?);
            }
            "--portable" => portable = true,
            "--require-approval" => require_approval = true,
            "--approve-stdin" => approve = true,
            "--accept-code" => {
                let val = next_value(args, &mut idx, "--accept-code")?;
                if val.trim().is_empty() {
                    return Err(M2Error::Cli(
                        "`--accept-code` must not be empty".to_string(),
                    ));
                }
                accept_code = Some(val.to_string());
            }
            "--peer-name" => {
                let val = next_value(args, &mut idx, "--peer-name")?;
                if val.trim().is_empty() {
                    return Err(M2Error::Cli("`--peer-name` must not be empty".to_string()));
                }
                peer_name = Some(val.to_string());
            }
            "--peer-fingerprint" => {
                let val = next_value(args, &mut idx, "--peer-fingerprint")?;
                let parsed = DeviceFingerprint::parse_hex(val).map_err(|err| {
                    M2Error::Cli(format!("invalid `--peer-fingerprint` value: {err}"))
                })?;
                peer_fp = Some(parsed);
            }
            "--permissions" => {
                let val = next_value(args, &mut idx, "--permissions")?;
                let parsed = DevicePermissions::parse_list(val)
                    .map_err(|err| M2Error::Cli(format!("invalid `--permissions` value: {err}")))?;
                permissions = Some(parsed);
            }
            "--remote" => {
                let val = next_value(args, &mut idx, "--remote")?;
                remote_addr = Some(parse_socket_addr(val, "--remote")?);
            }
            "--code" => {
                let val = next_value(args, &mut idx, "--code")?;
                if val.trim().is_empty() {
                    return Err(M2Error::Cli("`--code` must not be empty".to_string()));
                }
                remote_code = Some(val.to_string());
            }
            "--fingerprint" => {
                let val = next_value(args, &mut idx, "--fingerprint")?;
                expected_fp = Some(
                    CertificateFingerprint::parse_hex(val)
                        .map_err(|err| M2Error::Cli(format!("invalid `--fingerprint`: {err}")))?,
                );
            }
            "--favorite" => favorite = true,
            "--allow-loopback" => allow_loopback = true,
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            unknown => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{unknown}` for `pair` (run with `--help`)"
                )));
            }
        }
        idx += 1;
    }

    if (require_approval || approve) && (remote_addr.is_some() || accept_code.is_some() || portable)
    {
        return Err(M2Error::Cli(
            "approval requires a persistent host invitation".into(),
        ));
    }
    let action = if approve {
        if require_approval
            || name.is_some()
            || addr.is_some()
            || ttl_secs.is_some()
            || remote_code.is_some()
            || peer_name.is_some()
            || peer_fp.is_some()
            || permissions.is_some()
            || expected_fp.is_some()
            || favorite
            || allow_loopback
        {
            return Err(M2Error::Cli(
                "unexpected arguments for --approve-stdin".into(),
            ));
        }
        PairAction::Approve
    } else if let Some(remote_addr) = remote_addr {
        if accept_code.is_some() || addr.is_some() || ttl_secs.is_some() || peer_fp.is_some() {
            return Err(M2Error::Cli(
                "`--remote` cannot be combined with `--accept-code`, `--addr`, `--ttl-secs`, or `--peer-fingerprint`"
                    .to_string(),
            ));
        }
        let code = remote_code.ok_or_else(|| {
            M2Error::Cli("`pair --remote <ip:port>` requires `--code <XXXX-XXXX>`".to_string())
        })?;
        PairAction::Remote {
            remote_addr,
            code,
            client_name: name.unwrap_or_else(default_local_device_name),
            host_name_override: peer_name,
            expected_fingerprint: expected_fp,
            favorite,
            allow_loopback,
        }
    } else if let Some(code) = accept_code {
        if name.is_some()
            || addr.is_some()
            || ttl_secs.is_some()
            || remote_code.is_some()
            || expected_fp.is_some()
            || favorite
            || allow_loopback
        {
            return Err(M2Error::Cli(
                "`--name`, `--addr`, `--ttl-secs`, `--code`, `--fingerprint`, `--favorite`, and `--allow-loopback` cannot be combined with `--accept-code`"
                    .to_string(),
            ));
        }
        let peer_name = peer_name.ok_or_else(|| {
            M2Error::Cli("`pair --accept-code` requires `--peer-name <name>`".to_string())
        })?;
        let peer_fingerprint = peer_fp.ok_or_else(|| {
            M2Error::Cli("`pair --accept-code` requires `--peer-fingerprint <hex>`".to_string())
        })?;
        PairAction::Accept {
            code,
            peer_name,
            peer_fingerprint,
            permissions: permissions.unwrap_or_else(DevicePermissions::mvp_default),
        }
    } else {
        if peer_name.is_some()
            || peer_fp.is_some()
            || permissions.is_some()
            || remote_code.is_some()
            || expected_fp.is_some()
            || favorite
            || allow_loopback
        {
            return Err(M2Error::Cli(
                "`--peer-name`, `--peer-fingerprint`, `--permissions`, `--code`, `--fingerprint`, `--favorite`, and `--allow-loopback` require `--accept-code` or `--remote`"
                    .to_string(),
            ));
        }
        PairAction::Generate {
            require_approval,
            name: name.unwrap_or_else(default_local_device_name),
            addr: addr.unwrap_or_else(|| "127.0.0.1:4433".to_string()),
            ttl_secs: ttl_secs.unwrap_or(DEFAULT_PAIRING_TTL_SECS),
        }
    };

    Ok(CliAction::Pair(PairCliConfig {
        config_dir,
        portable,
        action,
        output_format: selected_format.unwrap_or(OutputFormat::Text),
    }))
}

fn parse_connect_args(args: &[String]) -> Result<CliAction, M2Error> {
    let mut target: Option<String> = None;
    let mut config_dir: Option<PathBuf> = None;
    let mut portable = false;
    let mut remember_pairing = false;
    let mut pair_code_stdin = false;
    let mut reconnect_window_secs = DEFAULT_RECONNECT_WINDOW.as_secs();
    let mut allow_loopback = false;
    let mut fingerprint: Option<CertificateFingerprint> = None;
    let mut decoder = DecoderChoice::Auto;
    let mut render = RenderSinkChoice::Headless;
    let mut viewer_bin: Option<PathBuf> = None;
    let mut lang = ViewerLang::En;
    let mut max_frames = 0u64;
    let mut preferred_width = 0u32;
    let mut preferred_height = 0u32;
    let mut selected_input: Option<bool> = None;
    let mut input_mode = InputModeChoice::AutoTranslate;
    let mut idle_timeout_secs = DEFAULT_MAX_IDLE_TIMEOUT.as_secs();
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--config-dir" => {
                let val = next_value(args, &mut idx, "--config-dir")?;
                config_dir = Some(parse_non_empty_path(val, "--config-dir")?);
            }
            "--portable" => portable = true,
            "--remember-pairing" => remember_pairing = true,
            "--pair-code-stdin" => pair_code_stdin = true,
            "--reconnect-window-secs" => {
                let val = next_value(args, &mut idx, "--reconnect-window-secs")?;
                reconnect_window_secs = parse_u64(val, "--reconnect-window-secs")?;
            }
            "--allow-loopback" => allow_loopback = true,
            "--fingerprint" => {
                let val = next_value(args, &mut idx, "--fingerprint")?;
                fingerprint = Some(
                    CertificateFingerprint::parse_hex(val)
                        .map_err(|err| M2Error::Cli(format!("invalid `--fingerprint`: {err}")))?,
                );
            }
            "--decoder" => {
                let val = next_value(args, &mut idx, "--decoder")?;
                decoder = parse_decoder_choice(val)?;
            }
            "--render" => {
                let val = next_value(args, &mut idx, "--render")?;
                render = match val {
                    "headless" => RenderSinkChoice::Headless,
                    "macos-window" => RenderSinkChoice::MacOsWindow,
                    "linux-window" => RenderSinkChoice::LinuxWindow,
                    "stdio-pipe" => RenderSinkChoice::StdioPipe,
                    other => {
                        return Err(M2Error::Cli(format!(
                            "invalid `--render` value `{other}` (expected headless|macos-window|linux-window|stdio-pipe)"
                        )));
                    }
                };
            }
            "--viewer-bin" => {
                let val = next_value(args, &mut idx, "--viewer-bin")?;
                viewer_bin = Some(parse_non_empty_path(val, "--viewer-bin")?);
            }
            "--lang" => {
                let val = next_value(args, &mut idx, "--lang")?;
                lang = match val.to_ascii_lowercase().as_str() {
                    "en" => ViewerLang::En,
                    "pl" => ViewerLang::Pl,
                    other => {
                        return Err(M2Error::Cli(format!(
                            "invalid `--lang` value `{other}` (expected en|pl)"
                        )));
                    }
                };
            }
            "--max-frames" => {
                let val = next_value(args, &mut idx, "--max-frames")?;
                max_frames = parse_u64(val, "--max-frames")?;
            }
            "--preferred-width" => {
                let val = next_value(args, &mut idx, "--preferred-width")?;
                preferred_width = parse_u32(val, "--preferred-width")?;
            }
            "--preferred-height" => {
                let val = next_value(args, &mut idx, "--preferred-height")?;
                preferred_height = parse_u32(val, "--preferred-height")?;
            }
            "--input" => select_bool_flag(&mut selected_input, true, "--input", "--no-input")?,
            "--no-input" => select_bool_flag(&mut selected_input, false, "--input", "--no-input")?,
            "--input-mode" => {
                let val = next_value(args, &mut idx, "--input-mode")?;
                input_mode = match val {
                    "auto-translate" => InputModeChoice::AutoTranslate,
                    "physical" => InputModeChoice::Physical,
                    other => {
                        return Err(M2Error::Cli(format!(
                            "invalid `--input-mode` value `{other}` (expected auto-translate|physical)"
                        )));
                    }
                };
            }
            "--idle-timeout-secs" => {
                let val = next_value(args, &mut idx, "--idle-timeout-secs")?;
                idle_timeout_secs = parse_u64(val, "--idle-timeout-secs")?;
            }
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            other if other.starts_with('-') => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{other}` for `connect` (run with `--help`)"
                )));
            }
            positional => {
                if target.is_some() {
                    return Err(M2Error::Cli(format!(
                        "unexpected extra positional target `{positional}` for `connect`"
                    )));
                }
                if positional.trim().is_empty() {
                    return Err(M2Error::Cli(
                        "`connect` target must not be empty".to_string(),
                    ));
                }
                target = Some(positional.to_string());
            }
        }
        idx += 1;
    }

    let target = target.ok_or_else(|| {
        M2Error::Cli(
            "`connect` requires `<target>` (paired device name/ID or ip:port; run with `--help`)"
                .to_string(),
        )
    })?;
    if (preferred_width == 0) != (preferred_height == 0) {
        return Err(M2Error::Cli(
            "`--preferred-width` and `--preferred-height` must both be positive or both be 0"
                .to_string(),
        ));
    }

    if pair_code_stdin && (!portable || remember_pairing || target.parse::<SocketAddr>().is_err()) {
        return Err(M2Error::Cli(
            "--pair-code-stdin requires a portable ip:port session without --remember-pairing"
                .into(),
        ));
    }
    Ok(CliAction::Connect(ConnectCliConfig {
        pair_code_stdin,
        target,
        config_dir,
        portable,
        remember_pairing,
        reconnect_window_secs,
        allow_loopback,
        fingerprint,
        decoder,
        render,
        viewer_bin,
        lang,
        max_frames,
        preferred_width,
        preferred_height,
        enable_input: selected_input.unwrap_or(true),
        input_mode,
        idle_timeout_secs,
        output_format: selected_format.unwrap_or(OutputFormat::Text),
    }))
}

fn parse_status_args(args: &[String]) -> Result<CliAction, M2Error> {
    let mut config_dir: Option<PathBuf> = None;
    let mut portable = false;
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--config-dir" => {
                let val = next_value(args, &mut idx, "--config-dir")?;
                config_dir = Some(parse_non_empty_path(val, "--config-dir")?);
            }
            "--portable" => portable = true,
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            unknown => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{unknown}` for `status` (run with `--help`)"
                )));
            }
        }
        idx += 1;
    }

    Ok(CliAction::Status(StatusCliConfig {
        config_dir,
        portable,
        output_format: selected_format.unwrap_or(OutputFormat::Text),
    }))
}

fn parse_disconnect_args(args: &[String]) -> Result<CliAction, M2Error> {
    let mut target: Option<String> = None;
    let mut config_dir: Option<PathBuf> = None;
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--config-dir" => {
                let val = next_value(args, &mut idx, "--config-dir")?;
                config_dir = Some(parse_non_empty_path(val, "--config-dir")?);
            }
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            other if other.starts_with('-') => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{other}` for `disconnect` (run with `--help`)"
                )));
            }
            positional => {
                if target.is_some() {
                    return Err(M2Error::Cli(format!(
                        "unexpected extra positional target `{positional}` for `disconnect`"
                    )));
                }
                if positional.trim().is_empty() {
                    return Err(M2Error::Cli(
                        "`disconnect` target must not be empty".to_string(),
                    ));
                }
                target = Some(positional.to_string());
            }
        }
        idx += 1;
    }

    Ok(CliAction::Disconnect(DisconnectCliConfig {
        target,
        config_dir,
        output_format: selected_format.unwrap_or(OutputFormat::Text),
    }))
}

fn parse_diagnostics_args(args: &[String]) -> Result<CliAction, M2Error> {
    let mut config_dir: Option<PathBuf> = None;
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--config-dir" => {
                let val = next_value(args, &mut idx, "--config-dir")?;
                config_dir = Some(parse_non_empty_path(val, "--config-dir")?);
            }
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            unknown => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{unknown}` for `diagnostics` (run with `--help`)"
                )));
            }
        }
        idx += 1;
    }

    Ok(CliAction::Diagnostics(DiagnosticsCliConfig {
        config_dir,
        output_format: selected_format.unwrap_or(OutputFormat::Text),
    }))
}

fn parse_wake_args(args: &[String]) -> Result<CliAction, M2Error> {
    let mut target: Option<String> = None;
    let mut config_dir: Option<PathBuf> = None;
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--config-dir" => {
                let val = next_value(args, &mut idx, "--config-dir")?;
                config_dir = Some(parse_non_empty_path(val, "--config-dir")?);
            }
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            other if other.starts_with('-') => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{other}` for `wake` (run with `--help`)"
                )));
            }
            positional => {
                if target.is_some() {
                    return Err(M2Error::Cli(format!(
                        "unexpected extra positional target `{positional}` for `wake`"
                    )));
                }
                if positional.trim().is_empty() {
                    return Err(M2Error::Cli("`wake` target must not be empty".to_string()));
                }
                target = Some(positional.to_string());
            }
        }
        idx += 1;
    }

    let target = target.ok_or_else(|| {
        M2Error::Cli("`wake` requires `<target>` (run with `--help`)".to_string())
    })?;

    Ok(CliAction::Wake(WakeCliConfig {
        target,
        config_dir,
        output_format: selected_format.unwrap_or(OutputFormat::Text),
    }))
}

fn parse_verify_mvp_args(args: &[String]) -> Result<CliAction, M2Error> {
    let mut cfg = VerifyMvpConfig::default();
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--width" => {
                let val = next_value(args, &mut idx, "--width")?;
                cfg.width = parse_positive_u32(val, "--width")?;
            }
            "--height" => {
                let val = next_value(args, &mut idx, "--height")?;
                cfg.height = parse_positive_u32(val, "--height")?;
            }
            "--fps" => {
                let val = next_value(args, &mut idx, "--fps")?;
                cfg.fps = parse_positive_u32(val, "--fps")?;
            }
            "--frames" => {
                let val = next_value(args, &mut idx, "--frames")?;
                cfg.frames = parse_positive_u64(val, "--frames")?;
            }
            "--clicks" => {
                let val = next_value(args, &mut idx, "--clicks")?;
                cfg.clicks = parse_positive_u32(val, "--clicks")?;
            }
            "--bitrate-kbps" => {
                let val = next_value(args, &mut idx, "--bitrate-kbps")?;
                cfg.bitrate_kbps = parse_positive_u32(val, "--bitrate-kbps")?;
            }
            "--pace-realtime" => cfg.pace_realtime = true,
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            unknown => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{unknown}` for `verify-mvp` (run with `--help`)"
                )));
            }
        }
        idx += 1;
    }

    cfg.output_format = selected_format.unwrap_or(OutputFormat::Text);
    Ok(CliAction::VerifyMvp(cfg))
}

fn parse_apps_args(args: &[String]) -> Result<CliAction, M2Error> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Err(M2Error::Cli(
            "`apps` requires a subcommand (`catalog`, `windows`, `launch`, `capabilities`, `lock-state`, or `workspaces`; run with `--help`)"
                .to_string(),
        ));
    };

    match sub {
        "-h" | "--help" => Ok(CliAction::Help),
        "-V" | "--version" => Ok(CliAction::Version),
        "catalog" => parse_apps_catalog_args(&args[1..]),
        "windows" => parse_apps_windows_args(&args[1..]),
        "launch" => parse_apps_launch_args(&args[1..]),
        "capabilities" => parse_apps_simple_args(&args[1..], AppsAction::Capabilities, false),
        "lock-state" => parse_apps_simple_args(&args[1..], AppsAction::LockState, false),
        "workspaces" => parse_apps_simple_args(&args[1..], AppsAction::Workspaces, true),
        other => Err(M2Error::Cli(format!(
            "unrecognized `apps` subcommand `{other}` (expected `catalog`, `windows`, `launch`, `capabilities`, `lock-state`, or `workspaces`)"
        ))),
    }
}

fn parse_apps_simple_args(
    args: &[String],
    action: AppsAction,
    allow_config_dir: bool,
) -> Result<CliAction, M2Error> {
    let mut config_dir: Option<PathBuf> = None;
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--config-dir" if allow_config_dir => {
                let val = next_value(args, &mut idx, "--config-dir")?;
                config_dir = Some(parse_non_empty_path(val, "--config-dir")?);
            }
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            unknown => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{unknown}` for `apps` (run with `--help`)"
                )));
            }
        }
        idx += 1;
    }

    Ok(CliAction::Apps(AppsCliConfig {
        config_dir,
        action,
        output_format: selected_format.unwrap_or(OutputFormat::Text),
    }))
}

fn parse_apps_catalog_args(args: &[String]) -> Result<CliAction, M2Error> {
    let mut target: Option<String> = None;
    let mut search: Option<String> = None;
    let mut include_running = true;
    let mut allow_loopback = false;
    let mut config_dir: Option<PathBuf> = None;
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--search" => {
                let val = next_value(args, &mut idx, "--search")?;
                search = Some(val.to_string());
            }
            "--no-running" => include_running = false,
            "--allow-loopback" => allow_loopback = true,
            "--config-dir" => {
                let val = next_value(args, &mut idx, "--config-dir")?;
                config_dir = Some(parse_non_empty_path(val, "--config-dir")?);
            }
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            flag if flag.starts_with('-') => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{flag}` for `apps catalog` (run with `--help`)"
                )));
            }
            positional => {
                if target.is_some() {
                    return Err(M2Error::Cli(format!(
                        "unexpected extra positional target `{positional}` for `apps catalog`"
                    )));
                }
                target = Some(positional.to_string());
            }
        }
        idx += 1;
    }

    Ok(CliAction::Apps(AppsCliConfig {
        config_dir,
        action: AppsAction::Catalog {
            target,
            search,
            include_running,
            allow_loopback,
        },
        output_format: selected_format.unwrap_or(OutputFormat::Text),
    }))
}

fn parse_apps_windows_args(args: &[String]) -> Result<CliAction, M2Error> {
    let mut target: Option<String> = None;
    let mut allow_loopback = false;
    let mut config_dir: Option<PathBuf> = None;
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--allow-loopback" => allow_loopback = true,
            "--config-dir" => {
                let val = next_value(args, &mut idx, "--config-dir")?;
                config_dir = Some(parse_non_empty_path(val, "--config-dir")?);
            }
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            flag if flag.starts_with('-') => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{flag}` for `apps windows` (run with `--help`)"
                )));
            }
            positional => {
                if target.is_some() {
                    return Err(M2Error::Cli(format!(
                        "unexpected extra positional target `{positional}` for `apps windows`"
                    )));
                }
                target = Some(positional.to_string());
            }
        }
        idx += 1;
    }

    Ok(CliAction::Apps(AppsCliConfig {
        config_dir,
        action: AppsAction::Windows {
            target,
            allow_loopback,
        },
        output_format: selected_format.unwrap_or(OutputFormat::Text),
    }))
}

fn parse_apps_launch_args(args: &[String]) -> Result<CliAction, M2Error> {
    let mut target: Option<String> = None;
    let mut app_id: Option<String> = None;
    let mut render = RenderSinkChoice::Headless;
    let mut viewer_bin: Option<PathBuf> = None;
    let mut lang = ViewerLang::En;
    let mut input_mode = InputModeChoice::AutoTranslate;
    let mut project_id: Option<String> = None;
    let mut policy = AppsLaunchPolicyChoice::ReuseOrLaunch;
    let mut allow_loopback = false;
    let mut portable = false;
    let mut config_dir: Option<PathBuf> = None;
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--app" => {
                let val = next_value(args, &mut idx, "--app")?;
                app_id = Some(val.to_string());
            }
            "--render" => {
                let val = next_value(args, &mut idx, "--render")?;
                render = match val {
                    "headless" => RenderSinkChoice::Headless,
                    "macos-window" => RenderSinkChoice::MacOsWindow,
                    "linux-window" => RenderSinkChoice::LinuxWindow,
                    "stdio-pipe" => RenderSinkChoice::StdioPipe,
                    other => {
                        return Err(M2Error::Cli(format!(
                            "invalid `--render` value `{other}` (expected headless|macos-window|linux-window|stdio-pipe)"
                        )));
                    }
                };
            }
            "--viewer-bin" => {
                let val = next_value(args, &mut idx, "--viewer-bin")?;
                viewer_bin = Some(parse_non_empty_path(val, "--viewer-bin")?);
            }
            "--lang" => {
                let val = next_value(args, &mut idx, "--lang")?;
                lang = match val {
                    "en" => ViewerLang::En,
                    "pl" => ViewerLang::Pl,
                    other => {
                        return Err(M2Error::Cli(format!(
                            "invalid `--lang` value `{other}` (expected en|pl)"
                        )));
                    }
                };
            }
            "--input-mode" => {
                let val = next_value(args, &mut idx, "--input-mode")?;
                input_mode = match val {
                    "auto-translate" => InputModeChoice::AutoTranslate,
                    "physical" => InputModeChoice::Physical,
                    other => {
                        return Err(M2Error::Cli(format!(
                            "invalid `--input-mode` value `{other}` (expected auto-translate|physical)"
                        )));
                    }
                };
            }
            "--project" => {
                let val = next_value(args, &mut idx, "--project")?;
                project_id = Some(val.to_string());
            }
            "--policy" => {
                let val = next_value(args, &mut idx, "--policy")?;
                policy = match val {
                    "reuse-or-launch" => AppsLaunchPolicyChoice::ReuseOrLaunch,
                    "attach-only" => AppsLaunchPolicyChoice::AttachOnly,
                    "always-new" => AppsLaunchPolicyChoice::AlwaysNew,
                    "ask" => AppsLaunchPolicyChoice::Ask,
                    other => {
                        return Err(M2Error::Cli(format!(
                            "invalid `--policy` value `{other}` (expected reuse-or-launch|attach-only|always-new|ask)"
                        )));
                    }
                };
            }
            "--allow-loopback" => allow_loopback = true,
            "--portable" => portable = true,
            "--config-dir" => {
                let val = next_value(args, &mut idx, "--config-dir")?;
                config_dir = Some(parse_non_empty_path(val, "--config-dir")?);
            }
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            flag if flag.starts_with('-') => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{flag}` for `apps launch` (run with `--help`)"
                )));
            }
            positional => {
                if target.is_some() {
                    return Err(M2Error::Cli(format!(
                        "unexpected extra positional target `{positional}` for `apps launch`"
                    )));
                }
                if positional.trim().is_empty() {
                    return Err(M2Error::Cli(
                        "`apps launch` target must not be empty".to_string(),
                    ));
                }
                target = Some(positional.to_string());
            }
        }
        idx += 1;
    }

    let target = target.ok_or_else(|| {
        M2Error::Cli("`apps launch` requires `<target>` (run with `--help`)".to_string())
    })?;
    let app_id = app_id.ok_or_else(|| {
        M2Error::Cli("`apps launch` requires `--app <app_id>` (run with `--help`)".to_string())
    })?;

    Ok(CliAction::Apps(AppsCliConfig {
        config_dir,
        action: AppsAction::Launch {
            target,
            app_id,
            render,
            viewer_bin,
            lang,
            input_mode,
            project_id,
            policy,
            allow_loopback,
            portable,
        },
        output_format: selected_format.unwrap_or(OutputFormat::Text),
    }))
}

fn parse_access_args(args: &[String]) -> Result<CliAction, M2Error> {
    let Some(first) = args.first().map(String::as_str) else {
        return Err(M2Error::Cli(
            "`access` requires a subcommand (`list`, `set-preset`, `check`, `block`, `unpair`, or `revoke-person`; run with `--help`)"
                .to_string(),
        ));
    };

    match first {
        "-h" | "--help" => Ok(CliAction::Help),
        "-V" | "--version" => Ok(CliAction::Version),
        "list" => parse_access_list_args(&args[1..]),
        "set-preset" => parse_access_set_preset_args(&args[1..]),
        "check" => parse_access_check_args(&args[1..]),
        "block" => parse_access_device_action_args(&args[1..], false),
        "unpair" => parse_access_device_action_args(&args[1..], true),
        "revoke-person" => parse_access_revoke_person_args(&args[1..]),
        // macOS CliCommandBuilder shorthand: `quickmote-cli access --device <id> --preset <p> [--allow-app ...]`
        flag if flag.starts_with("--") => parse_access_set_preset_args(args),
        other => Err(M2Error::Cli(format!(
            "unrecognized `access` subcommand `{other}` (expected `list`, `set-preset`, `check`, `block`, `unpair`, or `revoke-person`)"
        ))),
    }
}

fn parse_access_list_args(args: &[String]) -> Result<CliAction, M2Error> {
    let mut device_id: Option<String> = None;
    let mut config_dir: Option<PathBuf> = None;
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--device" => {
                let val = next_value(args, &mut idx, "--device")?;
                if val.trim().is_empty() {
                    return Err(M2Error::Cli("`--device` must not be empty".to_string()));
                }
                device_id = Some(val.to_string());
            }
            "--config-dir" => {
                let val = next_value(args, &mut idx, "--config-dir")?;
                config_dir = Some(parse_non_empty_path(val, "--config-dir")?);
            }
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            unknown => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{unknown}` for `access list` (run with `--help`)"
                )));
            }
        }
        idx += 1;
    }

    Ok(CliAction::Access(AccessCliConfig {
        config_dir,
        action: AccessAction::List { device_id },
        output_format: selected_format.unwrap_or(OutputFormat::Text),
    }))
}

fn parse_access_set_preset_args(args: &[String]) -> Result<CliAction, M2Error> {
    let mut device_id: Option<String> = None;
    let mut preset: Option<PermissionPreset> = None;
    let mut allowed_app_ids: Vec<String> = Vec::new();
    let mut role: Option<Role> = None;
    let mut config_dir: Option<PathBuf> = None;
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--device" => {
                let val = next_value(args, &mut idx, "--device")?;
                if val.trim().is_empty() {
                    return Err(M2Error::Cli("`--device` must not be empty".to_string()));
                }
                device_id = Some(val.to_string());
            }
            "--preset" => {
                let val = next_value(args, &mut idx, "--preset")?;
                preset = Some(
                    PermissionPreset::parse(val).map_err(|err| M2Error::Cli(err.to_string()))?,
                );
            }
            "--app" | "--allow-app" => {
                let flag = args[idx].as_str();
                let val = next_value(args, &mut idx, flag)?;
                if val.trim().is_empty() {
                    return Err(M2Error::Cli(format!("`{flag}` must not be empty")));
                }
                allowed_app_ids.push(val.to_string());
            }
            "--role" => {
                let val = next_value(args, &mut idx, "--role")?;
                role = Some(Role::parse(val).map_err(|err| M2Error::Cli(err.to_string()))?);
            }
            "--config-dir" => {
                let val = next_value(args, &mut idx, "--config-dir")?;
                config_dir = Some(parse_non_empty_path(val, "--config-dir")?);
            }
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            unknown => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{unknown}` for `access set-preset` (run with `--help`)"
                )));
            }
        }
        idx += 1;
    }

    let device_id = device_id
        .ok_or_else(|| M2Error::Cli("`access set-preset` requires `--device <id>`".to_string()))?;
    let preset = preset.ok_or_else(|| {
        M2Error::Cli(
            "`access set-preset` requires `--preset <my-devices|desktop-only|apps-only|selected-apps|view-only|custom>`"
                .to_string(),
        )
    })?;

    Ok(CliAction::Access(AccessCliConfig {
        config_dir,
        action: AccessAction::SetPreset {
            device_id,
            preset,
            allowed_app_ids,
            role,
        },
        output_format: selected_format.unwrap_or(OutputFormat::Text),
    }))
}

fn parse_access_check_args(args: &[String]) -> Result<CliAction, M2Error> {
    let mut device_id: Option<String> = None;
    let mut kind: Option<AccessCheckKind> = None;
    let mut app_id: Option<String> = None;
    let mut config_dir: Option<PathBuf> = None;
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--device" => {
                let val = next_value(args, &mut idx, "--device")?;
                if val.trim().is_empty() {
                    return Err(M2Error::Cli("`--device` must not be empty".to_string()));
                }
                device_id = Some(val.to_string());
            }
            "--kind" => {
                let val = next_value(args, &mut idx, "--kind")?;
                kind = Some(match val {
                    "desktop" => AccessCheckKind::Desktop,
                    "apps-catalog" => AccessCheckKind::AppsCatalog,
                    "app-window" => AccessCheckKind::AppWindow,
                    "selected-app" => AccessCheckKind::SelectedApp,
                    other => {
                        return Err(M2Error::Cli(format!(
                            "invalid `--kind` value `{other}` (expected desktop|apps-catalog|app-window|selected-app)"
                        )));
                    }
                });
            }
            "--app" => {
                let val = next_value(args, &mut idx, "--app")?;
                if val.trim().is_empty() {
                    return Err(M2Error::Cli("`--app` must not be empty".to_string()));
                }
                app_id = Some(val.to_string());
            }
            "--config-dir" => {
                let val = next_value(args, &mut idx, "--config-dir")?;
                config_dir = Some(parse_non_empty_path(val, "--config-dir")?);
            }
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            unknown => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{unknown}` for `access check` (run with `--help`)"
                )));
            }
        }
        idx += 1;
    }

    let device_id = device_id
        .ok_or_else(|| M2Error::Cli("`access check` requires `--device <id>`".to_string()))?;
    let kind = kind.ok_or_else(|| {
        M2Error::Cli(
            "`access check` requires `--kind <desktop|apps-catalog|app-window|selected-app>`"
                .to_string(),
        )
    })?;

    Ok(CliAction::Access(AccessCliConfig {
        config_dir,
        action: AccessAction::Check {
            device_id,
            kind,
            app_id,
        },
        output_format: selected_format.unwrap_or(OutputFormat::Text),
    }))
}

fn parse_access_device_action_args(args: &[String], is_unpair: bool) -> Result<CliAction, M2Error> {
    let sub_name = if is_unpair { "unpair" } else { "block" };
    let mut device_id: Option<String> = None;
    let mut config_dir: Option<PathBuf> = None;
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--device" => {
                let val = next_value(args, &mut idx, "--device")?;
                if val.trim().is_empty() {
                    return Err(M2Error::Cli("`--device` must not be empty".to_string()));
                }
                device_id = Some(val.to_string());
            }
            "--config-dir" => {
                let val = next_value(args, &mut idx, "--config-dir")?;
                config_dir = Some(parse_non_empty_path(val, "--config-dir")?);
            }
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            unknown => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{unknown}` for `access {sub_name}` (run with `--help`)"
                )));
            }
        }
        idx += 1;
    }

    let device_id = device_id
        .ok_or_else(|| M2Error::Cli(format!("`access {sub_name}` requires `--device <id>`")))?;

    let action = if is_unpair {
        AccessAction::Unpair { device_id }
    } else {
        AccessAction::Block { device_id }
    };

    Ok(CliAction::Access(AccessCliConfig {
        config_dir,
        action,
        output_format: selected_format.unwrap_or(OutputFormat::Text),
    }))
}

fn parse_access_revoke_person_args(args: &[String]) -> Result<CliAction, M2Error> {
    let mut person_id: Option<String> = None;
    let mut config_dir: Option<PathBuf> = None;
    let mut selected_format: Option<OutputFormat> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--person" => {
                let val = next_value(args, &mut idx, "--person")?;
                if val.trim().is_empty() {
                    return Err(M2Error::Cli("`--person` must not be empty".to_string()));
                }
                person_id = Some(val.to_string());
            }
            "--config-dir" => {
                let val = next_value(args, &mut idx, "--config-dir")?;
                config_dir = Some(parse_non_empty_path(val, "--config-dir")?);
            }
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            unknown => {
                return Err(M2Error::Cli(format!(
                    "unrecognized argument `{unknown}` for `access revoke-person` (run with `--help`)"
                )));
            }
        }
        idx += 1;
    }

    let person_id = person_id.ok_or_else(|| {
        M2Error::Cli("`access revoke-person` requires `--person <person_id>`".to_string())
    })?;

    Ok(CliAction::Access(AccessCliConfig {
        config_dir,
        action: AccessAction::RevokePerson { person_id },
        output_format: selected_format.unwrap_or(OutputFormat::Text),
    }))
}

fn parse_non_empty_path(val: &str, flag: &str) -> Result<PathBuf, M2Error> {
    if val.trim().is_empty() {
        return Err(M2Error::Cli(format!("`{flag}` path must not be empty")));
    }
    Ok(PathBuf::from(val))
}

fn parse_bool_str(val: &str, flag: &str) -> Result<bool, M2Error> {
    match val.to_ascii_lowercase().as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(M2Error::Cli(format!(
            "invalid boolean `{other}` for `{flag}` (expected true|false)"
        ))),
    }
}

fn next_value<'a>(args: &'a [String], idx: &mut usize, flag: &str) -> Result<&'a str, M2Error> {
    *idx += 1;
    args.get(*idx)
        .map(String::as_str)
        .ok_or_else(|| M2Error::Cli(format!("missing value for `{flag}`")))
}

fn parse_socket_addr(val: &str, flag: &str) -> Result<SocketAddr, M2Error> {
    val.parse::<SocketAddr>()
        .map_err(|_| M2Error::Cli(format!("invalid socket address `{val}` for `{flag}`")))
}

fn parse_encoder_choice(val: &str) -> Result<EncoderChoice, M2Error> {
    match val {
        "auto" => Ok(EncoderChoice::Auto),
        "vaapi" => Ok(EncoderChoice::VaApi),
        "nvenc" => Ok(EncoderChoice::Nvenc),
        "videotoolbox" => Ok(EncoderChoice::VideoToolbox),
        "x264" => Ok(EncoderChoice::X264),
        "fake" => Ok(EncoderChoice::Fake),
        other => Err(M2Error::Cli(format!(
            "invalid `--encoder` value `{other}` (expected auto|vaapi|nvenc|videotoolbox|x264|fake)"
        ))),
    }
}

fn parse_decoder_choice(val: &str) -> Result<DecoderChoice, M2Error> {
    match val {
        "auto" => Ok(DecoderChoice::Auto),
        "videotoolbox" => Ok(DecoderChoice::VideoToolbox),
        "software" => Ok(DecoderChoice::Software),
        "fake" => Ok(DecoderChoice::Fake),
        other => Err(M2Error::Cli(format!(
            "invalid `--decoder` value `{other}` (expected auto|videotoolbox|software|fake)"
        ))),
    }
}

fn parse_u32(val: &str, flag: &str) -> Result<u32, M2Error> {
    val.parse::<u32>()
        .map_err(|_| M2Error::Cli(format!("invalid integer `{val}` for `{flag}`")))
}

fn parse_positive_u32(val: &str, flag: &str) -> Result<u32, M2Error> {
    let parsed = parse_u32(val, flag)?;
    if parsed == 0 {
        return Err(M2Error::Cli(format!("`{flag}` must be greater than zero")));
    }
    Ok(parsed)
}

fn parse_u64(val: &str, flag: &str) -> Result<u64, M2Error> {
    val.parse::<u64>()
        .map_err(|_| M2Error::Cli(format!("invalid integer `{val}` for `{flag}`")))
}

fn parse_positive_u64(val: &str, flag: &str) -> Result<u64, M2Error> {
    let parsed = parse_u64(val, flag)?;
    if parsed == 0 {
        return Err(M2Error::Cli(format!("`{flag}` must be greater than zero")));
    }
    Ok(parsed)
}

fn parse_positive_f64(val: &str, flag: &str) -> Result<f64, M2Error> {
    let parsed = val.parse::<f64>().map_err(|_| {
        M2Error::Cli(format!(
            "invalid floating-point number `{val}` for `{flag}`"
        ))
    })?;
    if !parsed.is_finite() || parsed <= 0.0 {
        return Err(M2Error::Cli(format!(
            "`{flag}` must be a finite number greater than zero"
        )));
    }
    Ok(parsed)
}

fn select_bool_flag(
    slot: &mut Option<bool>,
    value: bool,
    true_flag: &str,
    false_flag: &str,
) -> Result<(), M2Error> {
    if let Some(existing) = *slot {
        if existing != value {
            return Err(M2Error::Cli(format!(
                "cannot specify both `{true_flag}` and `{false_flag}`"
            )));
        }
    }
    *slot = Some(value);
    Ok(())
}

fn select_format(slot: &mut Option<OutputFormat>, next: OutputFormat) -> Result<(), M2Error> {
    if let Some(existing) = *slot {
        if existing != next {
            return Err(M2Error::Cli(
                "cannot specify both `--text` and `--json`".to_string(),
            ));
        }
    }
    *slot = Some(next);
    Ok(())
}

fn default_local_device_name() -> String {
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "quickmote-host".to_string())
}
