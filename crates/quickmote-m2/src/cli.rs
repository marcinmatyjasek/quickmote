//! Command-line argument parsing and configuration types for `quickmote-m2`.

use std::net::SocketAddr;
use std::path::PathBuf;

use quickmote_capture::DEFAULT_PORTAL_PROFILE;
use quickmote_transport::{CertificateFingerprint, DEFAULT_MAX_IDLE_TIMEOUT};

use crate::error::M2Error;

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
    /// Target average encoding bitrate in kilobits per second (default: `12000`).
    pub bitrate_kbps: u32,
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
    /// QUIC maximum idle timeout in seconds (`0` disables idle timeout; default: `120`).
    pub idle_timeout_secs: u64,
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

/// Parsed top-level CLI action for `quickmote-m2`.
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
}

/// Returns formatted CLI help text.
#[must_use]
pub fn help_text() -> &'static str {
    "quickmote-m2 - Quickmote QUIC video host streamer, macOS viewer bridge, input control, and latency benchmarks\n\
\n\
USAGE:\n\
    quickmote-m2 <SUBCOMMAND> [OPTIONS]\n\
\n\
SUBCOMMANDS:\n\
    host                 Start a QUIC H.264 video streaming host with optional M3 remote input injection\n\
    client               Connect to a Quickmote QUIC host and decode/render video with optional M3 input\n\
    loopback-bench       Run an in-process QUIC loopback video benchmark\n\
    click-latency-bench  Measure real-clock click-to-display latency over QUIC loopback or a live remote host\n\
    m4-matrix-bench      Run the M4 isolated 4-scenario benchmark matrix (clean, loss, bandwidth, bulk)\n\
    compare-rustdesk     Emit a RustDesk measurement template or compare Quickmote vs RustDesk JSON reports\n\
    verify-macos         Run the M5 macOS host ScreenCaptureKit, CGEvent, QUIC loopback, and 5-state audit\n\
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
    --frames <u64>                                   Max frames to send (default: 0 = until disconnect)\n\
    --pace-realtime                                  Pace synthetic capture at target FPS\n\
    --input <auto|wayland|macos|fake|none>           Remote input injector (default: auto)\n\
    --input-backend <auto|mutter|portal>             Wayland RemoteDesktop D-Bus backend (default: auto)\n\
    --cursor <local|embedded>                        Cursor mode: local (0ms client cursor, default) or embedded (host video cursor)\n\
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
GLOBAL OPTIONS:\n\
    -h, --help                                       Print help information and exit\n\
    -V, --version                                    Print version information and exit\n"
}

/// Returns formatted CLI version line.
#[must_use]
pub fn version_text() -> String {
    format!("quickmote-m2 {}", env!("CARGO_PKG_VERSION"))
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
            "missing subcommand (`host`, `client`, `loopback-bench`, `click-latency-bench`, `m4-matrix-bench`, or `compare-rustdesk`; run with `--help`)"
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
        unknown => Err(M2Error::Cli(format!(
            "unrecognized subcommand `{unknown}` (expected `host`, `client`, `loopback-bench`, `click-latency-bench`, `m4-matrix-bench`, `compare-rustdesk`, or `verify-macos`; run with `--help`)"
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
    let mut frames = 0u64;
    let mut pace_realtime = false;
    let mut input = InputInjectorChoice::Auto;
    let mut input_backend = InputBackendChoice::Auto;
    let mut cursor = CursorModeChoice::Local;
    let mut idle_timeout_secs = DEFAULT_MAX_IDLE_TIMEOUT.as_secs();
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
            "--idle-timeout-secs" => {
                let val = next_value(args, &mut idx, "--idle-timeout-secs")?;
                idle_timeout_secs = parse_u64(val, "--idle-timeout-secs")?;
            }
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
        frames,
        pace_realtime,
        input,
        input_backend,
        cursor,
        idle_timeout_secs,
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
                    other => {
                        return Err(M2Error::Cli(format!(
                            "invalid `--render` value `{other}` (expected headless|macos-window|linux-window)"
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

    Ok(CliAction::Client(ClientCliConfig {
        connect,
        allow_loopback,
        fingerprint,
        decoder,
        render,
        viewer_bin,
        lang,
        max_frames,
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

fn parse_positive_u32(val: &str, flag: &str) -> Result<u32, M2Error> {
    let parsed = val
        .parse::<u32>()
        .map_err(|_| M2Error::Cli(format!("invalid integer `{val}` for `{flag}`")))?;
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
