//! Command-line argument parsing and runtime execution for `quickmote-m1-bench`.

use std::env;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;

use quickmote_capture::{
    default_restore_token_dir, has_persisted_restore_token, select_linux_capture_strategy,
    CaptureError, CapturePixelFormat, FrameSource, LinuxSessionContext, PortalCursorMode,
    PortalSourceType, SyntheticFrameSource, SyntheticSourceConfig, WaylandBackendPreference,
    WaylandPortalCaptureConfig, WaylandPortalFrameSource, DEFAULT_PORTAL_PROFILE,
};
use quickmote_media::{
    probe_ffmpeg_backend_usable, probe_ffmpeg_encoders, Codec, CodecNegotiator, EncoderBackendKind,
    EncoderConfig, EncoderSelectionPolicy, FakeVideoEncoder, FfmpegH264Encoder, NegotiatedEncoder,
    PixelFormat, VideoDimensions, VideoEncoder,
};
use quickmote_probe::model::{Platform, ProbeReport, SupportStatus};
use quickmote_probe::run_live_probe;
use quickmote_probe::sanitize::sanitize_text;

use crate::pipeline::{run_capture_encode_pipeline, PipelineRunReport};
use crate::verify::{evaluate_ubuntu_verification, UbuntuVerificationReport};
use crate::BenchError;

/// Output serialization format selected on the command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    /// Human-readable plain text report.
    Text,
    /// Machine-readable RFC 8259 JSON report.
    Json,
}

/// Capture source selection for the `run` subcommand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceChoice {
    /// Deterministic in-process test-pattern generator.
    Synthetic,
    /// Linux Wayland ScreenCast portal + PipeWire capture.
    Wayland,
    /// Linux X11 screen grabber (`x11grab`).
    X11,
    /// Automatic selection for the current host platform.
    Auto,
}

/// Encoder backend selection for the `run` subcommand.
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

/// Parsed options for the `run` subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOptions {
    /// Capture source to read frames from (default: [`SourceChoice::Synthetic`]).
    pub source: SourceChoice,
    /// Encoder backend to use (default: [`EncoderChoice::Auto`]).
    pub encoder: EncoderChoice,
    /// Frame width in pixels (default: `1280`).
    pub width: u32,
    /// Frame height in pixels (default: `720`).
    pub height: u32,
    /// Target frame rate in frames per second (default: `60`).
    pub fps: u32,
    /// Number of frames to capture and encode (default: `30`).
    pub frames: u64,
    /// Target average encoding bitrate in kbps (default: `6000`).
    pub bitrate_kbps: u32,
    /// When `true`, pace synthetic capture to real-time `fps` intervals (default: `false`).
    pub pace_realtime: bool,
    /// When `true`, forbid interactive Wayland portal pickers and require a persisted
    /// `restore_token` (default: `false`).
    pub unattended: bool,
    /// Portal source type requested for `--source wayland` (default: `Monitor`).
    pub portal_source: PortalSourceChoice,
    /// Wayland D-Bus backend preference (`Auto`, `Mutter`, or `Portal`; default: `Auto`).
    pub wayland_backend: WaylandBackendChoice,
    /// Logical restore-token store profile name (default: `"default"`).
    pub profile: String,
    /// Optional filesystem path to write the raw Annex-B H.264 bitstream.
    pub output_h264: Option<PathBuf>,
    /// Output format (`Text` or `Json`; default: [`OutputFormat::Text`]).
    pub output_format: OutputFormat,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            source: SourceChoice::Synthetic,
            encoder: EncoderChoice::Auto,
            width: 1280,
            height: 720,
            fps: 60,
            frames: 30,
            bitrate_kbps: 6000,
            pace_realtime: false,
            unattended: false,
            portal_source: PortalSourceChoice::Monitor,
            wayland_backend: WaylandBackendChoice::Auto,
            profile: DEFAULT_PORTAL_PROFILE.to_string(),
            output_h264: None,
            output_format: OutputFormat::Text,
        }
    }
}

/// Parsed options for the `verify-ubuntu` subcommand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifyOptions {
    /// Output format (`Text` or `Json`; default: [`OutputFormat::Text`]).
    pub output_format: OutputFormat,
    /// Number of frames to capture and encode when running on Linux (default: `30`).
    pub frames: u64,
}

impl Default for VerifyOptions {
    fn default() -> Self {
        Self {
            output_format: OutputFormat::Text,
            frames: 30,
        }
    }
}

/// Parsed top-level CLI command for `quickmote-m1-bench`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    /// Run the capture-to-H.264-encode pipeline benchmark.
    Run(RunOptions),
    /// Run Milestone M1 Ubuntu verification and emit the 5-state matrix report.
    VerifyUbuntu(VerifyOptions),
    /// Print CLI help text and exit with status `0`.
    Help,
    /// Print CLI version text and exit with status `0`.
    Version,
}

/// Returns formatted CLI help text.
#[must_use]
pub fn help_text() -> &'static str {
    "quickmote-m1-bench - Milestone M1 capture-to-H.264 benchmark and Ubuntu verifier\n\
\n\
USAGE:\n\
    quickmote-m1-bench <SUBCOMMAND> [OPTIONS]\n\
\n\
SUBCOMMANDS:\n\
    run              Run the capture-to-H.264-encode pipeline benchmark\n\
    verify-ubuntu    Evaluate M1 Ubuntu capture and H.264 verification matrix\n\
\n\
RUN OPTIONS:\n\
    --source <synthetic|wayland|x11|auto>            Capture source (default: synthetic)\n\
    --encoder <auto|vaapi|nvenc|videotoolbox|x264|fake>  Encoder backend (default: auto)\n\
    --width <u32>                                    Frame width (default: 1280)\n\
    --height <u32>                                   Frame height (default: 720)\n\
    --fps <u32>                                      Target FPS (default: 60)\n\
    --frames <u64>                                   Frames to encode (default: 30)\n\
    --bitrate-kbps <u32>                             Target bitrate in kbps (default: 6000)\n\
    --pace-realtime                                  Pace synthetic capture at target FPS\n\
    --unattended                                     Require zero-picker capture (Mutter direct or persisted restore_token)\n\
    --portal-source <monitor|virtual>                Wayland source type (default: monitor)\n\
    --wayland-backend <auto|mutter|portal>           Wayland D-Bus backend (default: auto)\n\
    --profile <name>                                 Restore token store profile (default: default)\n\
    --output-h264 <path>                             Write raw Annex-B H.264 stream to path\n\
    --text                                           Emit human-readable text report (default)\n\
    --json                                           Emit sanitized RFC 8259 JSON report\n\
\n\
VERIFY-UBUNTU OPTIONS:\n\
    --frames <u64>                                   Frames to encode on Linux (default: 30)\n\
    --text                                           Emit human-readable text report (default)\n\
    --json                                           Emit sanitized RFC 8259 JSON report\n\
\n\
GLOBAL OPTIONS:\n\
    -h, --help                                       Print help information and exit\n\
    -V, --version                                    Print version information and exit\n"
}

/// Returns formatted CLI version line.
#[must_use]
pub fn version_text() -> String {
    format!("quickmote-m1-bench {}", env!("CARGO_PKG_VERSION"))
}

/// Parses command-line arguments (excluding `argv[0]`).
///
/// # Errors
///
/// Returns a concise user-facing error message if the subcommand or any flag is invalid or
/// mutually exclusive options are combined.
pub fn parse_args<I, S>(args: I) -> Result<CliCommand, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let items: Vec<String> = args.into_iter().map(|s| s.as_ref().to_string()).collect();
    let Some(first) = items.first().map(String::as_str) else {
        return Err("missing subcommand (`run` or `verify-ubuntu`; run with `--help`)".to_string());
    };

    match first {
        "-h" | "--help" => Ok(CliCommand::Help),
        "-V" | "--version" => Ok(CliCommand::Version),
        "run" => parse_run_args(&items[1..]),
        "verify-ubuntu" => parse_verify_args(&items[1..]),
        unknown => Err(format!(
            "unrecognized subcommand `{unknown}` (expected `run` or `verify-ubuntu`; run with `--help`)"
        )),
    }
}

fn parse_run_args(args: &[String]) -> Result<CliCommand, String> {
    let mut opts = RunOptions::default();
    let mut selected_format: Option<OutputFormat> = None;
    let mut idx = 0;

    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliCommand::Help),
            "-V" | "--version" => return Ok(CliCommand::Version),
            "--source" => {
                let val = next_value(args, &mut idx, "--source")?;
                opts.source = match val {
                    "synthetic" => SourceChoice::Synthetic,
                    "wayland" => SourceChoice::Wayland,
                    "x11" => SourceChoice::X11,
                    "auto" => SourceChoice::Auto,
                    other => {
                        return Err(format!(
                            "invalid `--source` value `{other}` (expected synthetic|wayland|x11|auto)"
                        ));
                    }
                };
            }
            "--encoder" => {
                let val = next_value(args, &mut idx, "--encoder")?;
                opts.encoder = match val {
                    "auto" => EncoderChoice::Auto,
                    "vaapi" => EncoderChoice::VaApi,
                    "nvenc" => EncoderChoice::Nvenc,
                    "videotoolbox" => EncoderChoice::VideoToolbox,
                    "x264" => EncoderChoice::X264,
                    "fake" => EncoderChoice::Fake,
                    other => {
                        return Err(format!(
                            "invalid `--encoder` value `{other}` (expected auto|vaapi|nvenc|videotoolbox|x264|fake)"
                        ));
                    }
                };
            }
            "--width" => {
                let val = next_value(args, &mut idx, "--width")?;
                opts.width = parse_positive_u32(val, "--width")?;
            }
            "--height" => {
                let val = next_value(args, &mut idx, "--height")?;
                opts.height = parse_positive_u32(val, "--height")?;
            }
            "--fps" => {
                let val = next_value(args, &mut idx, "--fps")?;
                opts.fps = parse_positive_u32(val, "--fps")?;
            }
            "--frames" => {
                let val = next_value(args, &mut idx, "--frames")?;
                opts.frames = parse_positive_u64(val, "--frames")?;
            }
            "--bitrate-kbps" => {
                let val = next_value(args, &mut idx, "--bitrate-kbps")?;
                opts.bitrate_kbps = parse_positive_u32(val, "--bitrate-kbps")?;
            }
            "--pace-realtime" => {
                opts.pace_realtime = true;
            }
            "--unattended" => {
                opts.unattended = true;
            }
            "--portal-source" => {
                let val = next_value(args, &mut idx, "--portal-source")?;
                opts.portal_source = match val {
                    "monitor" => PortalSourceChoice::Monitor,
                    "virtual" => PortalSourceChoice::Virtual,
                    other => {
                        return Err(format!(
                            "invalid `--portal-source` value `{other}` (expected monitor|virtual)"
                        ));
                    }
                };
            }
            "--wayland-backend" => {
                let val = next_value(args, &mut idx, "--wayland-backend")?;
                opts.wayland_backend = match val {
                    "auto" => WaylandBackendChoice::Auto,
                    "mutter" => WaylandBackendChoice::Mutter,
                    "portal" => WaylandBackendChoice::Portal,
                    other => {
                        return Err(format!(
                            "invalid `--wayland-backend` value `{other}` (expected auto|mutter|portal)"
                        ));
                    }
                };
            }
            "--profile" => {
                let val = next_value(args, &mut idx, "--profile")?;
                if val.trim().is_empty() {
                    return Err("`--profile` must not be empty".to_string());
                }
                opts.profile = val.to_string();
            }
            "--output-h264" => {
                let val = next_value(args, &mut idx, "--output-h264")?;
                if val.trim().is_empty() {
                    return Err("`--output-h264` path must not be empty".to_string());
                }
                opts.output_h264 = Some(PathBuf::from(val));
            }
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            unknown => {
                return Err(format!(
                    "unrecognized argument `{unknown}` for `run` (run with `--help`)"
                ));
            }
        }
        idx += 1;
    }

    opts.output_format = selected_format.unwrap_or(OutputFormat::Text);
    Ok(CliCommand::Run(opts))
}

fn parse_verify_args(args: &[String]) -> Result<CliCommand, String> {
    let mut opts = VerifyOptions::default();
    let mut selected_format: Option<OutputFormat> = None;
    let mut idx = 0;

    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CliCommand::Help),
            "-V" | "--version" => return Ok(CliCommand::Version),
            "--frames" => {
                let val = next_value(args, &mut idx, "--frames")?;
                opts.frames = parse_positive_u64(val, "--frames")?;
            }
            "--text" => select_format(&mut selected_format, OutputFormat::Text)?,
            "--json" => select_format(&mut selected_format, OutputFormat::Json)?,
            unknown => {
                return Err(format!(
                    "unrecognized argument `{unknown}` for `verify-ubuntu` (run with `--help`)"
                ));
            }
        }
        idx += 1;
    }

    opts.output_format = selected_format.unwrap_or(OutputFormat::Text);
    Ok(CliCommand::VerifyUbuntu(opts))
}

fn next_value<'a>(args: &'a [String], idx: &mut usize, flag: &str) -> Result<&'a str, String> {
    *idx += 1;
    args.get(*idx)
        .map(String::as_str)
        .ok_or_else(|| format!("missing value for `{flag}`"))
}

fn parse_positive_u32(val: &str, flag: &str) -> Result<u32, String> {
    let parsed = val
        .parse::<u32>()
        .map_err(|_| format!("invalid integer `{val}` for `{flag}`"))?;
    if parsed == 0 {
        return Err(format!("`{flag}` must be greater than zero"));
    }
    Ok(parsed)
}

fn parse_positive_u64(val: &str, flag: &str) -> Result<u64, String> {
    let parsed = val
        .parse::<u64>()
        .map_err(|_| format!("invalid integer `{val}` for `{flag}`"))?;
    if parsed == 0 {
        return Err(format!("`{flag}` must be greater than zero"));
    }
    Ok(parsed)
}

fn select_format(slot: &mut Option<OutputFormat>, next: OutputFormat) -> Result<(), String> {
    if let Some(existing) = *slot {
        if existing != next {
            return Err("cannot specify both `--text` and `--json`".to_string());
        }
    }
    *slot = Some(next);
    Ok(())
}

/// Executes the `run` subcommand according to `opts`.
///
/// # Errors
///
/// Returns [`BenchError`] if the requested capture source is unsupported on the current platform,
/// encoder negotiation or initialization fails, the pipeline encounters a capture/encode error,
/// or writing `--output-h264` fails.
pub fn execute_run(opts: &RunOptions) -> Result<PipelineRunReport, BenchError> {
    let platform = Platform::current();
    let mut pre_warnings = Vec::new();

    let mut source: Box<dyn FrameSource> = match opts.source {
        SourceChoice::Synthetic => Box::new(SyntheticFrameSource::new(SyntheticSourceConfig {
            width: opts.width,
            height: opts.height,
            fps: opts.fps,
            pixel_format: CapturePixelFormat::Bgra8,
            max_frames: Some(opts.frames),
            pace_realtime: opts.pace_realtime,
        })?),
        SourceChoice::Wayland => {
            if platform != Platform::Linux {
                return Err(BenchError::UnsupportedSource(
                    "Linux capture backend `wayland` requires a Linux (Ubuntu) host; use `--source synthetic` or `--source auto` on non-Linux hosts."
                        .to_string(),
                ));
            }
            Box::new(connect_wayland_source(opts, !opts.unattended)?)
        }
        SourceChoice::X11 => {
            if platform != Platform::Linux {
                return Err(BenchError::UnsupportedSource(
                    "Linux capture backend `x11` requires a Linux (Ubuntu) host; use `--source synthetic` or `--source auto` on non-Linux hosts."
                        .to_string(),
                ));
            }
            return Err(BenchError::UnsupportedSource(
                "Direct live X11 capture requires an active X11 DISPLAY session; use `verify-ubuntu` or `--source synthetic` for headless benchmarks."
                    .to_string(),
            ));
        }
        SourceChoice::Auto => {
            if platform != Platform::Linux {
                pre_warnings.push(format!(
                    "Live Ubuntu desktop capture is unavailable on `{}`; selected synthetic frame source instead.",
                    platform.as_str()
                ));
                Box::new(SyntheticFrameSource::new(SyntheticSourceConfig {
                    width: opts.width,
                    height: opts.height,
                    fps: opts.fps,
                    pixel_format: CapturePixelFormat::Bgra8,
                    max_frames: Some(opts.frames),
                    pace_realtime: opts.pace_realtime,
                })?)
            } else {
                match connect_wayland_source(opts, false) {
                    Ok(live) => Box::new(live),
                    Err(BenchError::Capture(CaptureError::PermissionDenied(_)))
                        if !has_default_restore_token(&opts.profile) =>
                    {
                        pre_warnings.push(
                            "Zero-picker Wayland capture unavailable without a persisted restore_token; selected synthetic frame source."
                                .to_string(),
                        );
                        Box::new(SyntheticFrameSource::new(SyntheticSourceConfig {
                            width: opts.width,
                            height: opts.height,
                            fps: opts.fps,
                            pixel_format: CapturePixelFormat::Bgra8,
                            max_frames: Some(opts.frames),
                            pace_realtime: opts.pace_realtime,
                        })?)
                    }
                    Err(err) => return Err(err),
                }
            }
        }
    };

    let enc_config = EncoderConfig {
        dimensions: VideoDimensions::new(opts.width, opts.height)?,
        fps: opts.fps,
        bitrate_kbps: opts.bitrate_kbps,
        keyframe_interval: opts.fps.max(1),
        input_format: PixelFormat::Bgra8,
        vaapi_device: None,
    };

    let (mut encoder, negotiated): (Box<dyn VideoEncoder>, NegotiatedEncoder) = match opts.encoder {
        EncoderChoice::Fake => {
            let fake = FakeVideoEncoder::new(enc_config)?;
            let negotiated = NegotiatedEncoder {
                codec: Codec::H264,
                backend: EncoderBackendKind::Fake,
                fallback_used: false,
                reason: "manually selected fake H.264 encoder".to_string(),
            };
            (Box::new(fake), negotiated)
        }
        EncoderChoice::Auto => {
            let caps = probe_ffmpeg_encoders();
            let (negotiated, probe_warnings) = CodecNegotiator::negotiate_with_probe(
                &caps,
                &[Codec::H264],
                &EncoderSelectionPolicy::AutoHardwareFirst,
                |backend| {
                    probe_ffmpeg_backend_usable(backend, &enc_config)
                        .map_err(|err| sanitize_text(&err.to_string()))
                },
            )?;
            pre_warnings.extend(probe_warnings);
            let ffmpeg = FfmpegH264Encoder::new(negotiated.backend, enc_config)?;
            (Box::new(ffmpeg), negotiated)
        }
        EncoderChoice::VaApi
        | EncoderChoice::Nvenc
        | EncoderChoice::VideoToolbox
        | EncoderChoice::X264 => {
            let requested = match opts.encoder {
                EncoderChoice::VaApi => EncoderBackendKind::VaApi,
                EncoderChoice::Nvenc => EncoderBackendKind::Nvenc,
                EncoderChoice::VideoToolbox => EncoderBackendKind::VideoToolbox,
                EncoderChoice::X264 => EncoderBackendKind::SoftwareX264,
                EncoderChoice::Auto | EncoderChoice::Fake => unreachable!(),
            };
            let caps = probe_ffmpeg_encoders();
            let negotiated = CodecNegotiator::negotiate(
                &caps,
                &[Codec::H264],
                &EncoderSelectionPolicy::Manual {
                    codec: Codec::H264,
                    backend: requested,
                },
            )?;
            let ffmpeg = FfmpegH264Encoder::new(negotiated.backend, enc_config)?;
            (Box::new(ffmpeg), negotiated)
        }
    };

    let mut file_writer: Option<BufWriter<File>> = match &opts.output_h264 {
        Some(path) => Some(BufWriter::new(File::create(path)?)),
        None => None,
    };

    let mut report = {
        let output_ref: Option<&mut dyn Write> = match file_writer.as_mut() {
            Some(writer) => Some(writer),
            None => None,
        };
        run_capture_encode_pipeline(
            source.as_mut(),
            encoder.as_mut(),
            &negotiated,
            opts.fps,
            opts.bitrate_kbps,
            opts.frames,
            output_ref,
        )?
    };

    if !pre_warnings.is_empty() {
        pre_warnings.extend(report.warnings);
        report.warnings = pre_warnings;
    }

    Ok(report)
}

/// Executes the `verify-ubuntu` subcommand on the current host.
#[must_use]
pub fn execute_verify_ubuntu(opts: &VerifyOptions) -> UbuntuVerificationReport {
    let platform = Platform::current();
    let probe = run_live_probe();

    if platform != Platform::Linux {
        return evaluate_ubuntu_verification(platform, &probe, None, None);
    }

    let env_session_type = env::var("XDG_SESSION_TYPE")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let has_wayland_display = env::var_os("WAYLAND_DISPLAY").is_some();
    let x11_display = env::var("DISPLAY").ok().filter(|v| !v.trim().is_empty());
    let linux_ctx = build_linux_session_context(
        &probe,
        env_session_type.as_deref(),
        has_wayland_display,
        x11_display,
    );

    let bench_result = if select_linux_capture_strategy(&linux_ctx).is_ok() {
        let live_opts = RunOptions {
            source: SourceChoice::Wayland,
            encoder: EncoderChoice::Auto,
            unattended: true,
            wayland_backend: WaylandBackendChoice::Auto,
            frames: opts.frames,
            ..RunOptions::default()
        };
        match execute_run(&live_opts) {
            Ok(report) => Some(Ok(report)),
            Err(BenchError::Capture(
                CaptureError::PermissionDenied(_) | CaptureError::BackendUnavailable(_),
            )) if !has_default_restore_token(DEFAULT_PORTAL_PROFILE) => {
                let synthetic_opts = RunOptions {
                    source: SourceChoice::Synthetic,
                    encoder: EncoderChoice::Auto,
                    frames: opts.frames,
                    ..RunOptions::default()
                };
                Some(execute_run(&synthetic_opts))
            }
            Err(err) => Some(Err(err)),
        }
    } else {
        None
    };

    crate::verify::evaluate_ubuntu_verification_with_result(
        platform,
        &probe,
        Some(&linux_ctx),
        bench_result,
    )
}

/// Builds a [`LinuxSessionContext`] from a [`ProbeReport`] and desktop session environment hints.
///
/// Parses the actual capability IDs emitted by `quickmote-probe` (`session.desktop_environment`,
/// `display.outputs`, and `capture.portal_prerequisites`) so Linux verification accurately reflects
/// Wayland/X11, lock state, display count, PipeWire, and `xdg-desktop-portal` availability.
#[must_use]
pub fn build_linux_session_context(
    probe: &ProbeReport,
    env_session_type: Option<&str>,
    has_wayland_display: bool,
    x11_display: Option<String>,
) -> LinuxSessionContext {
    let find_cap = |id: &str| probe.capabilities.iter().find(|c| c.id == id);

    let session_cap = find_cap("session.desktop_environment");
    let display_cap = find_cap("display.outputs");
    let portal_cap = find_cap("capture.portal_prerequisites");

    let probe_session_type = session_cap
        .and_then(|c| parse_evidence_field(&c.evidence, "session_type"))
        .filter(|v| !v.is_empty() && *v != "unknown");

    let session_type = env_session_type
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or(probe_session_type)
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| {
            if has_wayland_display {
                "wayland".to_string()
            } else if x11_display.is_some() {
                "x11".to_string()
            } else {
                "tty".to_string()
            }
        });

    let is_locked = session_cap
        .and_then(|c| parse_evidence_bool(&c.evidence, "locked_hint"))
        .unwrap_or(false);

    let graphical_sessions = session_cap
        .and_then(|c| parse_evidence_usize(&c.evidence, "graphical_sessions"))
        .unwrap_or(0);
    let has_active_user_session = has_wayland_display
        || x11_display.is_some()
        || graphical_sessions > 0
        || session_cap.is_some_and(|c| c.status == SupportStatus::Confirmed);

    let connected_displays = display_cap
        .and_then(|c| parse_evidence_usize(&c.evidence, "connected"))
        .unwrap_or_else(|| {
            usize::from(display_cap.is_some_and(|c| c.status == SupportStatus::Confirmed))
        });

    let pipewire_available = portal_cap
        .and_then(|c| parse_evidence_bool(&c.evidence, "pipewire"))
        .unwrap_or(false);
    let portal_available = portal_cap
        .and_then(|c| parse_evidence_bool(&c.evidence, "xdg_desktop_portal"))
        .unwrap_or(false);

    LinuxSessionContext {
        session_type,
        is_locked,
        has_active_user_session,
        connected_displays,
        portal_available,
        pipewire_available,
        virtual_monitor_supported: false,
        x11_display,
    }
}

fn parse_evidence_field<'a>(evidence: &'a str, key: &str) -> Option<&'a str> {
    let prefix = format!("{key}=");
    for part in evidence.split(',') {
        let trimmed = part.trim();
        if let Some(rest) = trimmed.strip_prefix(&prefix) {
            let value = rest.split_whitespace().next().unwrap_or(rest).trim();
            return Some(value);
        }
    }
    None
}

fn parse_evidence_bool(evidence: &str, key: &str) -> Option<bool> {
    match parse_evidence_field(evidence, key)? {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn parse_evidence_usize(evidence: &str, key: &str) -> Option<usize> {
    parse_evidence_field(evidence, key)?.parse::<usize>().ok()
}

fn has_default_restore_token(profile: &str) -> bool {
    default_restore_token_dir()
        .ok()
        .and_then(|dir| has_persisted_restore_token(&dir, profile).ok())
        .unwrap_or(false)
}

fn connect_wayland_source(
    opts: &RunOptions,
    allow_interactive: bool,
) -> Result<WaylandPortalFrameSource, BenchError> {
    let token_store_dir = default_restore_token_dir()?;
    let source_types = match opts.portal_source {
        PortalSourceChoice::Monitor => vec![PortalSourceType::Monitor],
        PortalSourceChoice::Virtual => vec![PortalSourceType::Virtual],
    };
    let backend_preference = match opts.wayland_backend {
        WaylandBackendChoice::Auto => WaylandBackendPreference::Auto,
        WaylandBackendChoice::Mutter => WaylandBackendPreference::MutterDirect,
        WaylandBackendChoice::Portal => WaylandBackendPreference::XdgPortal,
    };
    let config = WaylandPortalCaptureConfig {
        width: opts.width,
        height: opts.height,
        fps: opts.fps,
        pixel_format: CapturePixelFormat::Bgra8,
        max_frames: Some(opts.frames),
        profile: opts.profile.clone(),
        token_store_dir,
        source_types,
        cursor_mode: PortalCursorMode::Embedded,
        allow_interactive,
        start_timeout_secs: if allow_interactive { 120 } else { 5 },
        backend_preference,
        connector: None,
    };
    Ok(WaylandPortalFrameSource::connect(config)?)
}
