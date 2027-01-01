//! Milestone M2 host streamer, client receiver, and end-to-end QUIC loopback benchmark runners.

use std::collections::VecDeque;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use quickmote_apps::catalog::CatalogQuery;
use quickmote_apps::unattended_peripherals::HostLockState;
use quickmote_capture::{
    check_macos_app_state, default_restore_token_dir, find_macos_app_window,
    find_macos_app_window_with_exclusions, has_persisted_restore_token,
    terminate_macos_app_gracefully, CaptureError, CapturePixelFormat, CaptureSourceInfo,
    CaptureSourceKind, CapturedFrame, DirectEncoderKind, DirectEncoderPreference, DirectVideoCodec,
    EncodedFrameSource, FrameSource, IsolatedKioskConfig, IsolatedKioskSession,
    MacOsAppWindowTarget, MacOsCaptureConfig, MacOsEncodedCaptureSource, MacOsEncodedConfig,
    MacOsScreenCaptureSource, PortalCursorMode, PortalSourceType, SyntheticFrameSource,
    SyntheticSourceConfig, WaylandBackendPreference, WaylandEncodedConfig,
    WaylandEncodedH264Source, WaylandPortalCaptureConfig, WaylandPortalFrameSource,
    X11EncodedCaptureSource,
};
use quickmote_core::{
    default_config_dir, load_existing_identity, load_or_create_identity, ClipboardSyncEngine,
    DeviceFingerprint, DisplayLayoutSnapshot, DisplayMode, HostLifecycleManager,
    HostRestoreSettings, HostStateBackend, MvpError, PermissionPreset, PreSessionState,
    StorageMode, SystemClipboardBackend,
};
use quickmote_input::{
    evdev, mac, sample_bgra_region, CgDisplayBounds, ClickLatencyCollector, ClickLatencySummary,
    FakeInputInjector, InputBackendKind, InputError, InputInjector, InputTranslator,
    KeyMappingMode, LinuxKeyMappingMode, LinuxToMacInputTranslator, MacKeyInput,
    MacOsCgEventInjector, MacOsInputConfig, MacOsWindowInputMode, NoopInputInjector, PixelRegion,
    RecordedInputAction, RegionColorDetector, RgbColor, WaylandInputBackendPreference,
    WaylandInputConfig, WaylandRemoteDesktopInjector, X11XTestConfig, X11XTestInjector,
};
use quickmote_media::{
    probe_ffmpeg_backend_usable, probe_ffmpeg_encoders, AdaptiveQualityController,
    ClientVideoMetricsCollector, ClientVideoMetricsSummary, Codec, CodecNegotiator, ContentMode,
    ContentModeClassifier, DecodedFrame, DecoderBackendKind, DecoderConfig, DecoderSelectionPolicy,
    EncodedPacket, EncoderBackendKind, EncoderConfig, EncoderSelectionPolicy, FakeVideoDecoder,
    FakeVideoEncoder, FfmpegH264Decoder, FfmpegH264Encoder, FrameDropKind, FrameTimestamps,
    MediaError, NegotiatedEncoder, NetworkFeedback, PixelFormat, QualityProfile, RawFrame,
    VideoDecoder, VideoDimensions, VideoEncoder, DEFAULT_MAX_LATENCY_SAMPLES,
};
#[cfg(target_os = "macos")]
use quickmote_media::{NativeVideoToolboxDecoder, NativeVideoToolboxEncoder};
use quickmote_probe::model::Platform;
use quickmote_probe::sanitize::{parse_json, sanitize_text, JsonValue};
use quickmote_protocol::{
    AudioDatagram, ButtonState, ClipboardMessage, ControlMessage, DropReason, FeatureFlags,
    FrameReassemblerConfig, InputEvent, InputEventPayload, KeyState, KeyframeRequestReason,
    ModifierFlags, MouseButton, NegotiationOffer, PointerPositionDatagram, ProtocolVersion,
    StreamPreamble, TlvField, AUDIO_DATAGRAM_HEADER_LEN,
};
use quickmote_transport::{
    classify_network_path, is_tailscale_ip, ClientAuthPolicy, ClientConnectConfig,
    ClientInputSender, ClientRecvEvent, ClientStreamPreferences, ClientVideoSession,
    ClipboardChannel, EphemeralIdentity, HostControlEvent, HostInputEvent, HostInputReceiver,
    HostStreamConfig, HostTransportStats, HostVideoSession, IncomingPeerConnectionWithState,
    NetworkPathKind, NetworkPolicy, QuicVideoServer, TransportError, TransportTimeouts,
    TrustPolicy, VideoStreamParams, TAILSCALE_SAFE_DATAGRAM_BYTES,
};
use tokio::sync::{mpsc, watch, Notify};

use crate::cli::{
    recommended_bitrate_kbps, AppInputModeChoice, ClickLatencyBenchConfig, ClientCliConfig,
    CursorModeChoice, DecoderChoice, EncoderChoice, HostCliConfig, HostSourceChoice,
    InputBackendChoice, InputInjectorChoice, InputModeChoice, LoopbackBenchConfig,
    PortalSourceChoice, RenderSinkChoice, ResolutionScaleChoice, WaylandBackendChoice,
};
use crate::error::M2Error;
use crate::input_pipe::{
    read_next_viewer_input, translate_linux_viewer_input, translate_viewer_input,
    TranslatedViewerInput,
};
use crate::sink::{
    FrameSink, HeadlessBenchSink, LinuxWindowSink, MacOsWindowSink, PipeViewerSink, ViewerTelemetry,
};

/// JSON schema version emitted by `quickmote-cli` reports.
pub const SCHEMA_VERSION: u32 = 1;

const HOST_PACKET_CHANNEL_CAPACITY: usize = 4;
const HOST_LIVE_PACKET_CHANNEL_CAPACITY: usize = 2;
const HOST_PRE_END_DRAIN_MS: u64 = 30;
const HOST_POST_END_CLOSE_WAIT_MS: u64 = 150;
const BG_APPS_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(2_500);
const CLIENT_CONSUMER_CHANNEL_CAPACITY: usize = 16;
const CLIENT_LIVE_CONSUMER_CHANNEL_CAPACITY: usize = 6;
// Cold decoder and window setup can outlast the opening burst. Share one deadline
// across the burst so a slow sink cannot renew its startup allowance on every frame.
const CLIENT_CONSUMER_STARTUP_BUDGET: Duration = Duration::from_millis(200);
// A retransmission can release several frames in decode order at once. Give the
// consumer a fraction of a 60 Hz frame to free a slot before breaking the chain.
const CLIENT_DELTA_SEND_TIMEOUT: Duration = Duration::from_millis(4);
const CLIENT_KEYFRAME_SEND_TIMEOUT: Duration = Duration::from_millis(20);
const CLIENT_INITIAL_SYNC_RETRY_INTERVAL: Duration = Duration::from_millis(400);
const CLIENT_DECODER_DRAIN_POLL: Duration = Duration::from_millis(10);
const MACOS_APP_LAUNCH_DEADLINE: Duration = Duration::from_millis(6_500);
const MACOS_APP_COLD_OFFSCREEN_TITLED_GRACE: Duration = Duration::from_millis(750);
const MACOS_APP_COLD_OFFSCREEN_UNTITLED_GRACE: Duration = Duration::from_millis(2_000);
const MACOS_APP_POLL_INTERVAL: Duration = Duration::from_millis(120);
const TAILSCALE_STATUS_PROBE_TIMEOUT: Duration = Duration::from_millis(750);
const MACOS_TAILSCALE_APP_CLI: &str = "/Applications/Tailscale.app/Contents/MacOS/Tailscale";
const TELEMETRY_FRAME_INTERVAL: u64 = 10;
const TELEMETRY_TIME_INTERVAL: Duration = Duration::from_millis(250);
const ROLLING_RATE_WINDOW: Duration = Duration::from_secs(2);
const CLIENT_CONTENT_MOTION_MIN_PACKET_BYTES: usize = 4_096;
const CLIENT_CONTENT_MOTION_MAX_INTERVAL: Duration = Duration::from_millis(80);

/// Complete session report produced by `quickmote-cli client` or `quickmote-cli loopback-bench`.
#[derive(Debug, Clone, PartialEq)]
pub struct M2SessionReport {
    /// JSON report schema version (`1`).
    pub schema_version: u32,
    /// Execution mode identifier (`"host"`, `"client"`, or `"loopback-bench"`).
    pub mode: String,
    /// Host/client platform and CPU architecture string (e.g. `"macos-aarch64"` or `"linux-x86_64"`).
    pub platform: String,
    /// Negotiated Quickmote wire protocol version (e.g. `"1.0"`).
    pub protocol_version: String,
    /// Negotiated video codec identifier (e.g. `"h264"`).
    pub codec: String,
    /// Active host encoder backend identifier (e.g. `"videotoolbox"`, `"software-x264"`, `"fake"`).
    pub encoder_backend: String,
    /// Whether the active host encoder backend is hardware-accelerated.
    pub encoder_hardware_accelerated: bool,
    /// Active client decoder backend identifier (e.g. `"videotoolbox"`, `"software-h264"`, `"fake"`).
    pub decoder_backend: String,
    /// Whether the active client decoder backend is hardware-accelerated.
    pub decoder_hardware_accelerated: bool,
    /// Active stream width in pixels.
    pub width: u32,
    /// Active stream height in pixels.
    pub height: u32,
    /// Target frame rate in frames per second advertised by the host.
    pub target_fps: u32,
    /// Classified transport network path (`"loopback"`, `"tailscale-direct"`, `"tailscale-relayed"`, or `"unknown"`).
    pub network_path: String,
    /// Active client presentation sink identifier (`"headless"`, `"macos-window"`, or `"pipe-viewer"`).
    pub render_sink: String,
    /// Aggregated client throughput, drop-rate, and per-stage latency percentile metrics.
    pub metrics: ClientVideoMetricsSummary,
    /// Non-fatal warnings recorded during negotiation or streaming.
    pub warnings: Vec<String>,
}

/// Summary report produced by `quickmote-cli host` after a streaming session completes.
#[derive(Debug, Clone, PartialEq)]
pub struct HostRunReport {
    /// JSON report schema version (`1`).
    pub schema_version: u32,
    /// Host platform and CPU architecture string.
    pub platform: String,
    /// Negotiated Quickmote wire protocol version (e.g. `"1.0"`).
    pub protocol_version: String,
    /// Negotiated video codec identifier (e.g. `"h264"`).
    pub codec: String,
    /// Active host encoder backend identifier.
    pub encoder_backend: String,
    /// Whether the active host encoder backend is hardware-accelerated.
    pub hardware_accelerated: bool,
    /// Active stream width in pixels.
    pub width: u32,
    /// Active stream height in pixels.
    pub height: u32,
    /// Target frame rate in frames per second.
    pub target_fps: u32,
    /// Total encoded frames transmitted as QUIC datagrams.
    pub frames_sent: u64,
    /// Total QUIC datagram fragments transmitted.
    pub datagrams_sent: u64,
    /// Total out-of-band `KeyframeRequest` messages received and handled from the client.
    pub keyframe_requests_handled: u64,
    /// Smoothed QUIC round-trip time estimate in milliseconds before connection close.
    pub rtt_ms: f64,
    /// Whether `FeatureFlags::INPUT_CONTROL` was negotiated for this session.
    pub input_control_negotiated: bool,
    /// Active host remote input injection backend identifier (e.g. `"mutter-remote-desktop"`, `"fake"`, `"disabled"`).
    pub input_backend: String,
    /// Total unreliable pointer position datagrams received and applied on the host.
    pub pointer_events_received: u64,
    /// Total reliable discrete input events received and applied on the host.
    pub input_events_received: u64,
    /// Non-fatal warnings recorded during startup or streaming.
    pub warnings: Vec<String>,
}

/// Functional verification summary for M3 remote input control executed over live QUIC loopback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct M3FunctionalChecks {
    /// Whether `FeatureFlags::INPUT_CONTROL` was negotiated during the session handshake.
    pub input_control_negotiated: bool,
    /// Number of unreliable pointer datagrams received on host datagram channel `1`.
    pub pointer_datagrams_received: u64,
    /// Whether mouse scroll events arrived intact on the host over the priority-30 stream.
    pub scroll_verified: bool,
    /// Whether ASCII and Polish UTF-8 diacritics (`"zażółć gęślą jaźń"`) arrived intact.
    pub polish_utf8_verified: bool,
    /// Whether macOS `Cmd+C` translated to Linux `Ctrl+C` under `AutoTranslate`.
    pub cmd_to_ctrl_shortcut_verified: bool,
    /// Whether terminal `Ctrl+C` was preserved verbatim as `Ctrl+C` under `AutoTranslate`.
    pub terminal_ctrl_preserved_verified: bool,
}

impl M3FunctionalChecks {
    /// Returns `true` when every M3 remote input functional check passed.
    #[must_use]
    pub const fn all_passed(&self) -> bool {
        self.input_control_negotiated
            && self.pointer_datagrams_received > 0
            && self.scroll_verified
            && self.polish_utf8_verified
            && self.cmd_to_ctrl_shortcut_verified
            && self.terminal_ctrl_preserved_verified
    }
}

/// Complete report produced by `quickmote-cli click-latency-bench`.
#[derive(Debug, Clone, PartialEq)]
pub struct ClickLatencyBenchReport {
    /// JSON report schema version (`1`).
    pub schema_version: u32,
    /// Execution mode identifier (`"click-latency-bench-loopback"` or `"click-latency-bench-remote"`).
    pub mode: String,
    /// Host/client platform and CPU architecture string.
    pub platform: String,
    /// Negotiated Quickmote wire protocol version (e.g. `"1.0"`).
    pub protocol_version: String,
    /// Negotiated video codec identifier (e.g. `"h264"`).
    pub codec: String,
    /// Active host encoder backend identifier.
    pub encoder_backend: String,
    /// Whether the active host encoder backend is hardware-accelerated.
    pub encoder_hardware_accelerated: bool,
    /// Active client decoder backend identifier.
    pub decoder_backend: String,
    /// Whether the active client decoder backend is hardware-accelerated.
    pub decoder_hardware_accelerated: bool,
    /// Active stream width in pixels.
    pub width: u32,
    /// Active stream height in pixels.
    pub height: u32,
    /// Target frame rate in frames per second.
    pub target_fps: u32,
    /// Classified transport network path (`"loopback"`, `"tailscale-direct"`, etc.).
    pub network_path: String,
    /// Aggregated single-clock click-to-display latency summary and MVP target check.
    pub click_latency: ClickLatencySummary,
    /// Functional M3 input checks (populated in loopback mode; `None` in remote live mode).
    pub functional_checks: Option<M3FunctionalChecks>,
    /// Total decoded frames observed during the benchmark session.
    pub frames_decoded: u64,
    /// Non-fatal warnings recorded during setup or measurement.
    pub warnings: Vec<String>,
}

/// Returns the canonical current `<os>-<arch>` platform string.
#[must_use]
pub fn current_platform_id() -> String {
    format!(
        "{}-{}",
        Platform::current().as_str(),
        std::env::consts::ARCH
    )
}

/// Builds a protocol negotiation offer supporting H.264, keyframe requests, diagnostics telemetry,
/// and optionally [`FeatureFlags::INPUT_CONTROL`] when `enable_input` is `true`.
#[must_use]
pub fn negotiation_offer(enable_input: bool) -> NegotiationOffer {
    negotiation_offer_with_touchpad(enable_input, enable_input)
}

/// Builds a protocol negotiation offer supporting H.264, HEVC, keyframe requests, diagnostics
/// telemetry, video FEC, optional [`FeatureFlags::INPUT_CONTROL`], and optional
/// [`FeatureFlags::TOUCHPAD_MULTITOUCH`].
#[must_use]
pub fn negotiation_offer_with_touchpad(
    enable_input: bool,
    enable_touchpad_multitouch: bool,
) -> NegotiationOffer {
    negotiation_offer_for_codec(enable_input, enable_touchpad_multitouch, Codec::H264)
}

/// Builds a protocol negotiation offer preferring `preferred_codec` first while advertising both
/// H.264 and HEVC so ultrawide streams (`width > 4096`) automatically negotiate hardware HEVC
/// without breaking H.264 compatibility.
#[must_use]
pub fn negotiation_offer_for_codec(
    enable_input: bool,
    enable_touchpad_multitouch: bool,
    preferred_codec: Codec,
) -> NegotiationOffer {
    let mut features = FeatureFlags::VIDEO_H264
        .union(FeatureFlags::VIDEO_HEVC)
        .union(FeatureFlags::KEYFRAME_REQUEST)
        .union(FeatureFlags::DIAGNOSTICS)
        .union(FeatureFlags::VIDEO_FEC);
    if enable_input {
        features = features
            .union(FeatureFlags::INPUT_CONTROL)
            .union(FeatureFlags::CLIENT_CURSOR);
        if enable_touchpad_multitouch {
            features = features.union(FeatureFlags::TOUCHPAD_MULTITOUCH);
        }
    }
    let codecs = match preferred_codec {
        Codec::Hevc => vec![Codec::Hevc, Codec::H264],
        Codec::H264 => vec![Codec::H264, Codec::Hevc],
        Codec::Av1 => vec![Codec::Av1, Codec::Hevc, Codec::H264],
    };
    NegotiationOffer {
        min_version: ProtocolVersion::V1_0,
        max_version: ProtocolVersion::CURRENT,
        features,
        codecs,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

/// Builds a protocol negotiation offer for v1.1 Seamless Apps sessions while keeping `v1.0` as
/// `min_version` so v0.1.5 desktop peers continue negotiating `v1.0` cleanly.
#[must_use]
pub fn negotiation_offer_for_apps(
    enable_input: bool,
    enable_touchpad_multitouch: bool,
    preferred_codec: Codec,
) -> NegotiationOffer {
    let mut offer =
        negotiation_offer_for_codec(enable_input, enable_touchpad_multitouch, preferred_codec);
    offer.max_version = ProtocolVersion::V1_1;
    offer.features = offer
        .features
        .union(FeatureFlags::APPS_SESSION)
        .union(FeatureFlags::WINDOW_MULTIPLEX)
        .union(FeatureFlags::APP_AUDIO);
    offer
}

// A kiosk without a matching Weston module already has a pointer in the
// framebuffer. Keep input active, but tell the viewer to hide its own cursor.
async fn app_client_cursor_available(source: HostSourceChoice) -> bool {
    if !cfg!(target_os = "linux") || source == HostSourceChoice::Synthetic {
        return true;
    }
    tokio::task::spawn_blocking(IsolatedKioskSession::supports_local_cursor)
        .await
        .unwrap_or(false)
}

/// Builds the default protocol negotiation offer supporting H.264, keyframe requests,
/// diagnostics telemetry, and M3 remote input control ([`FeatureFlags::INPUT_CONTROL`]).
#[must_use]
pub fn default_negotiation_offer() -> NegotiationOffer {
    negotiation_offer(true)
}

const fn convert_pixel_format(fmt: CapturePixelFormat) -> PixelFormat {
    match fmt {
        CapturePixelFormat::Bgra8 => PixelFormat::Bgra8,
        CapturePixelFormat::Rgb24 => PixelFormat::Rgb24,
        CapturePixelFormat::Nv12 => PixelFormat::Nv12,
    }
}

fn captured_to_raw_frame(frame: CapturedFrame) -> Result<RawFrame, M2Error> {
    let dimensions = VideoDimensions::new(frame.width, frame.height)?;
    let pixel_format = convert_pixel_format(frame.pixel_format);
    let timestamps = FrameTimestamps {
        capture_start_us: frame.capture_start_us,
        capture_done_us: frame.capture_done_us,
    };
    Ok(RawFrame::new(
        frame.sequence,
        dimensions,
        pixel_format,
        timestamps,
        frame.data,
    )?)
}

/// Constructed host video encoder paired with its negotiation metadata and any non-fatal warnings.
pub struct BuiltEncoder {
    /// Active video encoder ready to encode frames on a worker thread.
    pub encoder: Box<dyn VideoEncoder + Send>,
    /// Negotiated codec, backend, and fallback metadata.
    pub negotiated: NegotiatedEncoder,
    /// Non-fatal warnings collected while probing or falling back between backends.
    pub warnings: Vec<String>,
}

/// Instantiates a host video encoder according to `choice` and `enc_config`.
///
/// # Errors
///
/// Returns [`M2Error::Media`] if encoder negotiation or initialization fails.
pub fn build_encoder(
    choice: EncoderChoice,
    enc_config: EncoderConfig,
) -> Result<BuiltEncoder, M2Error> {
    let mut warnings = Vec::new();
    match choice {
        EncoderChoice::Fake => {
            let fake = FakeVideoEncoder::new(enc_config)?;
            let negotiated = NegotiatedEncoder {
                codec: Codec::H264,
                backend: EncoderBackendKind::Fake,
                fallback_used: false,
                reason: "manually selected fake H.264 encoder".to_string(),
            };
            Ok(BuiltEncoder {
                encoder: Box::new(fake),
                negotiated,
                warnings,
            })
        }
        EncoderChoice::Auto => {
            #[cfg(target_os = "macos")]
            {
                match NativeVideoToolboxEncoder::new_auto(enc_config.clone()) {
                    Ok(native) => {
                        let codec = native.codec();
                        let negotiated = NegotiatedEncoder {
                            codec,
                            backend: EncoderBackendKind::VideoToolbox,
                            fallback_used: false,
                            reason: format!(
                                "in-process Apple VideoToolbox {} encoder",
                                codec.as_str()
                            ),
                        };
                        return Ok(BuiltEncoder {
                            encoder: Box::new(native),
                            negotiated,
                            warnings,
                        });
                    }
                    Err(err) => {
                        warnings.push(sanitize_text(&format!(
                            "In-process Apple VideoToolbox encoder unavailable ({err}); falling back to FFmpeg probe."
                        )));
                    }
                }
            }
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
            warnings.extend(probe_warnings);
            if negotiated.fallback_used {
                warnings.push(sanitize_text(&format!(
                    "Software encoder fallback used: {}",
                    negotiated.reason
                )));
            }
            let ffmpeg = FfmpegH264Encoder::new(negotiated.backend, enc_config)?;
            Ok(BuiltEncoder {
                encoder: Box::new(ffmpeg),
                negotiated,
                warnings,
            })
        }
        EncoderChoice::VaApi
        | EncoderChoice::Nvenc
        | EncoderChoice::VideoToolbox
        | EncoderChoice::X264 => {
            #[cfg(target_os = "macos")]
            if matches!(choice, EncoderChoice::VideoToolbox) {
                match NativeVideoToolboxEncoder::new_auto(enc_config.clone()) {
                    Ok(native) => {
                        let codec = native.codec();
                        let negotiated = NegotiatedEncoder {
                            codec,
                            backend: EncoderBackendKind::VideoToolbox,
                            fallback_used: false,
                            reason: format!(
                                "manually selected in-process Apple VideoToolbox {} encoder",
                                codec.as_str()
                            ),
                        };
                        return Ok(BuiltEncoder {
                            encoder: Box::new(native),
                            negotiated,
                            warnings,
                        });
                    }
                    Err(err) => {
                        warnings.push(sanitize_text(&format!(
                            "In-process Apple VideoToolbox encoder unavailable ({err}); falling back to FFmpeg videotoolbox."
                        )));
                    }
                }
            }
            let requested = match choice {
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
            Ok(BuiltEncoder {
                encoder: Box::new(ffmpeg),
                negotiated,
                warnings,
            })
        }
    }
}

/// Instantiates a client video decoder according to `choice` and stream `dimensions` outputting
/// [`PixelFormat::Bgra8`].
///
/// # Errors
///
/// Returns [`M2Error::Media`] if decoder backend selection or initialization fails.
pub fn build_decoder(
    choice: DecoderChoice,
    dimensions: VideoDimensions,
) -> Result<Box<dyn VideoDecoder>, M2Error> {
    build_decoder_with_format(choice, dimensions, PixelFormat::Bgra8)
}

/// Instantiates a client video decoder according to `choice`, `dimensions`, and `output_format`.
///
/// # Errors
///
/// Returns [`M2Error::Media`] if decoder backend selection or initialization fails.
pub fn build_decoder_with_format(
    choice: DecoderChoice,
    dimensions: VideoDimensions,
    output_format: PixelFormat,
) -> Result<Box<dyn VideoDecoder>, M2Error> {
    build_decoder_with_format_and_codec(choice, dimensions, output_format, Codec::H264)
}

/// Instantiates a client video decoder according to `choice`, `dimensions`, `output_format`, and
/// negotiated `codec` (`H264` or `Hevc`).
///
/// # Errors
///
/// Returns [`M2Error::Media`] if decoder backend selection or initialization fails.
pub fn build_decoder_with_format_and_codec(
    choice: DecoderChoice,
    dimensions: VideoDimensions,
    output_format: PixelFormat,
    codec: Codec,
) -> Result<Box<dyn VideoDecoder>, M2Error> {
    match choice {
        DecoderChoice::Fake => {
            let decoder = FakeVideoDecoder::new(DecoderConfig {
                dimensions,
                output_format,
                policy: DecoderSelectionPolicy::Manual(DecoderBackendKind::Fake),
            })?;
            Ok(Box::new(decoder))
        }
        DecoderChoice::Auto => {
            let decoder_cfg = DecoderConfig {
                dimensions,
                output_format,
                policy: DecoderSelectionPolicy::AutoHardwareFirst,
            };
            #[cfg(target_os = "macos")]
            if let Ok(native) = NativeVideoToolboxDecoder::new(decoder_cfg.clone()) {
                return Ok(Box::new(native));
            }
            let decoder = FfmpegH264Decoder::new_with_codec(decoder_cfg, codec)?;
            Ok(Box::new(decoder))
        }
        DecoderChoice::VideoToolbox => {
            let decoder_cfg = DecoderConfig {
                dimensions,
                output_format,
                policy: DecoderSelectionPolicy::Manual(DecoderBackendKind::VideoToolbox),
            };
            #[cfg(target_os = "macos")]
            if let Ok(native) = NativeVideoToolboxDecoder::new(decoder_cfg.clone()) {
                return Ok(Box::new(native));
            }
            let decoder = FfmpegH264Decoder::new_with_codec(decoder_cfg, codec)?;
            Ok(Box::new(decoder))
        }
        DecoderChoice::Software => {
            let decoder = FfmpegH264Decoder::new_with_codec(
                DecoderConfig {
                    dimensions,
                    output_format,
                    policy: DecoderSelectionPolicy::SoftwareOnly,
                },
                codec,
            )?;
            Ok(Box::new(decoder))
        }
    }
}

const DEFAULT_MACOS_MAX_CAPTURE_WIDTH: u32 = 3840;
const DEFAULT_MACOS_MAX_CAPTURE_HEIGHT: u32 = 2160;
const MIN_CLIENT_PREFERRED_WIDTH: u32 = 320;
const MIN_CLIENT_PREFERRED_HEIGHT: u32 = 240;

/// Resolves macOS ScreenCaptureKit capture bounding-box dimensions and scale percentage
/// `(width, height, scale_percent)` from `config` and negotiated `client_prefs`.
///
/// - When `--width`/`--height` are explicitly set on the host, returns `(config.width, config.height, 100)`.
/// - When `--resolution-scale auto` is active and the client advertises valid preferred viewport
///   dimensions (`>= 320x240`), caps the bounding box to the client's viewport (clamped to
///   `3840x2160`) with `scale_percent = 100` so ScreenCaptureKit scales the Retina display once to
///   fit inside the client bounding box rather than shrinking twice.
/// - Otherwise (`native`, explicit `75`/`50`, or unspecified/tiny client preferences), falls back
///   to `(3840, 2160, config.resolution_scale.scale_percent())`.
#[must_use]
pub fn resolve_macos_capture_bounds(
    config: &HostCliConfig,
    client_prefs: ClientStreamPreferences,
) -> (u32, u32, u32) {
    if config.explicit_dimensions {
        (config.width, config.height, 100)
    } else if config.resolution_scale == ResolutionScaleChoice::Auto
        && client_prefs.preferred_width >= MIN_CLIENT_PREFERRED_WIDTH
        && client_prefs.preferred_height >= MIN_CLIENT_PREFERRED_HEIGHT
    {
        // Round down to even dimensions so macOS NV12 capture validation never rejects odd
        // client viewport sizes (e.g., from fractional display scaling on Linux).
        (
            client_prefs
                .preferred_width
                .min(DEFAULT_MACOS_MAX_CAPTURE_WIDTH)
                & !1,
            client_prefs
                .preferred_height
                .min(DEFAULT_MACOS_MAX_CAPTURE_HEIGHT)
                & !1,
            100,
        )
    } else {
        (
            DEFAULT_MACOS_MAX_CAPTURE_WIDTH,
            DEFAULT_MACOS_MAX_CAPTURE_HEIGHT,
            config.resolution_scale.scale_percent(),
        )
    }
}

/// Returns `true` when `QuickmoteMacCapture` should pass `--fit-height-ultrawide` so ultrawide
/// displays (`>= 2.1:1`) bound capture height to `preferred_height` and preserve horizontal resolution
/// for client Fit-Height panning instead of shrinking height to fit `preferred_width`.
#[must_use]
pub fn should_fit_height_ultrawide_macos(
    config: &HostCliConfig,
    client_prefs: ClientStreamPreferences,
) -> bool {
    !config.explicit_dimensions
        && config.resolution_scale == ResolutionScaleChoice::Auto
        && client_prefs.preferred_width >= MIN_CLIENT_PREFERRED_WIDTH
        && client_prefs.preferred_height >= MIN_CLIENT_PREFERRED_HEIGHT
}

fn effective_host_dimensions(config: &HostCliConfig) -> (u32, u32) {
    if config.explicit_dimensions {
        (config.width, config.height)
    } else {
        config
            .resolution_scale
            .scale_dimensions(config.width, config.height)
    }
}

fn effective_host_bitrate_kbps(
    config: &HostCliConfig,
    width: u32,
    height: u32,
    fps: u32,
    codec: Codec,
) -> u32 {
    if config.explicit_bitrate {
        config.bitrate_kbps
    } else {
        let base = recommended_bitrate_kbps(width, height, fps, codec);
        let scale = config.quality_profile.bitrate_scale_percent();
        let scaled = (u64::from(base) * u64::from(scale) + 50) / 100;
        u32::try_from(scaled).unwrap_or(base).clamp(4_000, 90_000)
    }
}

fn build_macos_capture_config(
    config: &HostCliConfig,
    max_frames: Option<u64>,
    client_prefs: ClientStreamPreferences,
    app_window: Option<MacOsAppWindowTarget>,
) -> MacOsCaptureConfig {
    let (width, height, scale_percent) = if app_window.is_some() {
        (0, 0, 100)
    } else {
        resolve_macos_capture_bounds(config, client_prefs)
    };
    let fit_height_ultrawide =
        app_window.is_none() && should_fit_height_ultrawide_macos(config, client_prefs);
    MacOsCaptureConfig {
        width,
        height,
        scale_percent,
        fps: config.fps,
        pixel_format: preferred_wayland_capture_format(width, height),
        display_id: config.display_id,
        window_id: app_window.map(|w| w.window_id),
        max_frames,
        capture_bin: None,
        start_timeout_secs: 10,
        show_cursor: config.cursor == CursorModeChoice::Embedded,
        fit_height_ultrawide,
    }
}

/// Extracts the numeric macOS `CGDirectDisplayID` from [`CaptureSourceInfo::display_id`]
/// (`"macos-display-<id> (...)"`), if present.
#[must_use]
pub fn parse_macos_source_display_id(source_display_id: &str) -> Option<u32> {
    let rest = source_display_id.strip_prefix("macos-display-")?;
    let digits = rest.split(|ch: char| !ch.is_ascii_digit()).next()?;
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u32>().ok()
}

fn build_host_source(
    config: &HostCliConfig,
    client_prefs: ClientStreamPreferences,
    app_window: Option<MacOsAppWindowTarget>,
) -> Result<(Box<dyn FrameSource + Send>, Vec<String>), M2Error> {
    let platform = Platform::current();
    let max_frames = (config.frames > 0).then_some(config.frames);
    let mut warnings = Vec::new();

    let (target_width, target_height) = effective_host_dimensions(config);

    match config.source {
        HostSourceChoice::Synthetic => {
            let source = SyntheticFrameSource::new(SyntheticSourceConfig {
                width: target_width,
                height: target_height,
                fps: config.fps,
                pixel_format: CapturePixelFormat::Bgra8,
                max_frames,
                pace_realtime: config.pace_realtime,
            })?;
            Ok((Box::new(source), warnings))
        }
        HostSourceChoice::Wayland => {
            if platform != Platform::Linux {
                return Err(M2Error::Cli(
                    "capture source `wayland` requires a Linux host; use `--source macos`, `--source synthetic`, or `--source auto`"
                        .to_string(),
                ));
            }
            let live = connect_wayland_source(config, max_frames, !config.unattended)?;
            Ok((Box::new(live), warnings))
        }
        HostSourceChoice::MacOs => {
            if platform != Platform::MacOs {
                return Err(M2Error::Cli(
                    "capture source `macos` requires a macOS host; use `--source wayland`, `--source synthetic`, or `--source auto`"
                        .to_string(),
                ));
            }
            let capture_cfg =
                build_macos_capture_config(config, max_frames, client_prefs, app_window);
            let live = MacOsScreenCaptureSource::connect(capture_cfg)?;
            Ok((Box::new(live), warnings))
        }
        HostSourceChoice::Auto => {
            if platform == Platform::MacOs {
                let capture_cfg =
                    build_macos_capture_config(config, max_frames, client_prefs, app_window);
                match MacOsScreenCaptureSource::connect(capture_cfg) {
                    Ok(live) => Ok((Box::new(live), warnings)),
                    Err(err) => {
                        warnings.push(sanitize_text(&format!(
                            "Live macOS ScreenCaptureKit capture unavailable ({err}); selected synthetic frame source."
                        )));
                        let source = SyntheticFrameSource::new(SyntheticSourceConfig {
                            width: target_width,
                            height: target_height,
                            fps: config.fps,
                            pixel_format: CapturePixelFormat::Bgra8,
                            max_frames,
                            pace_realtime: config.pace_realtime,
                        })?;
                        Ok((Box::new(source), warnings))
                    }
                }
            } else if platform != Platform::Linux {
                warnings.push(format!(
                    "Live desktop capture is unavailable on `{}`; selected synthetic frame source.",
                    platform.as_str()
                ));
                let source = SyntheticFrameSource::new(SyntheticSourceConfig {
                    width: target_width,
                    height: target_height,
                    fps: config.fps,
                    pixel_format: CapturePixelFormat::Bgra8,
                    max_frames,
                    pace_realtime: config.pace_realtime,
                })?;
                Ok((Box::new(source), warnings))
            } else {
                match connect_wayland_source(config, max_frames, false) {
                    Ok(live) => Ok((Box::new(live), warnings)),
                    Err(M2Error::Capture(CaptureError::PermissionDenied(_)))
                        if !has_default_restore_token(&config.profile) =>
                    {
                        warnings.push(
                            "Zero-picker Wayland capture unavailable without a persisted restore_token; selected synthetic frame source."
                                .to_string(),
                        );
                        let source = SyntheticFrameSource::new(SyntheticSourceConfig {
                            width: target_width,
                            height: target_height,
                            fps: config.fps,
                            pixel_format: CapturePixelFormat::Bgra8,
                            max_frames,
                            pace_realtime: config.pace_realtime,
                        })?;
                        Ok((Box::new(source), warnings))
                    }
                    Err(err) => Err(err),
                }
            }
        }
    }
}

fn has_default_restore_token(profile: &str) -> bool {
    default_restore_token_dir()
        .ok()
        .and_then(|dir| has_persisted_restore_token(&dir, profile).ok())
        .unwrap_or(false)
}

/// Selects the preferred Wayland PipeWire capture pixel format for `width` x `height`.
///
/// Uses [`CapturePixelFormat::Nv12`] (1.5 bytes/pixel) whenever both dimensions are even so
/// GStreamer and FFmpeg hardware encoders transfer ~2.67x fewer bytes with zero CPU `BGRA -> NV12`
/// conversion, falling back to [`CapturePixelFormat::Bgra8`] for odd dimensions.
#[must_use]
pub const fn preferred_wayland_capture_format(width: u32, height: u32) -> CapturePixelFormat {
    if width.is_multiple_of(2) && height.is_multiple_of(2) {
        CapturePixelFormat::Nv12
    } else {
        CapturePixelFormat::Bgra8
    }
}

fn connect_wayland_source(
    config: &HostCliConfig,
    max_frames: Option<u64>,
    allow_interactive: bool,
) -> Result<WaylandPortalFrameSource, M2Error> {
    let token_store_dir = default_restore_token_dir()?;
    let source_types = match config.portal_source {
        PortalSourceChoice::Monitor => vec![PortalSourceType::Monitor],
        PortalSourceChoice::Virtual => vec![PortalSourceType::Virtual],
    };
    let backend_preference = match config.wayland_backend {
        WaylandBackendChoice::Auto => WaylandBackendPreference::Auto,
        WaylandBackendChoice::Mutter => WaylandBackendPreference::MutterDirect,
        WaylandBackendChoice::Portal => WaylandBackendPreference::XdgPortal,
    };
    let (target_width, target_height) = effective_host_dimensions(config);
    let capture_config = WaylandPortalCaptureConfig {
        width: target_width,
        height: target_height,
        fps: config.fps,
        pixel_format: preferred_wayland_capture_format(target_width, target_height),
        max_frames,
        profile: config.profile.clone(),
        token_store_dir,
        source_types,
        cursor_mode: match config.cursor {
            CursorModeChoice::Local => PortalCursorMode::Hidden,
            CursorModeChoice::Embedded => PortalCursorMode::Embedded,
        },
        allow_interactive,
        start_timeout_secs: if allow_interactive { 120 } else { 5 },
        backend_preference,
        connector: None,
    };
    Ok(WaylandPortalFrameSource::connect(capture_config)?)
}

async fn wait_for_shutdown(shutdown: &mut Option<watch::Receiver<bool>>) {
    match shutdown {
        Some(rx) => {
            if *rx.borrow() {
                return;
            }
            loop {
                if rx.changed().await.is_err() || *rx.borrow() {
                    return;
                }
            }
        }
        None => std::future::pending::<()>().await,
    }
}

#[derive(Default)]
struct HostInputMailbox {
    latest_pointer: Option<PointerPositionDatagram>,
    last_button_ts_us: u64,
    events: std::collections::VecDeque<InputEvent>,
    closed: bool,
}

impl HostInputMailbox {
    fn push_pointer(&mut self, pos: PointerPositionDatagram) {
        if pos.client_ts_us == 0 || pos.client_ts_us > self.last_button_ts_us {
            self.latest_pointer = Some(pos);
        }
    }

    fn push_event(&mut self, event: InputEvent) {
        // Button coordinates are authoritative. An older datagram can still be
        // pending here, or arrive later on a different QUIC channel.
        if matches!(
            event.payload,
            InputEventPayload::MouseButton { .. } | InputEventPayload::ReleaseAll
        ) {
            self.last_button_ts_us = self.last_button_ts_us.max(event.client_ts_us);
            if self
                .latest_pointer
                .is_some_and(|p| p.client_ts_us <= self.last_button_ts_us)
            {
                self.latest_pointer = None;
            }
        }
        self.events.push_back(event);
    }
}

struct CloseMailboxOnDrop(Arc<(Mutex<HostInputMailbox>, Condvar)>);

impl Drop for CloseMailboxOnDrop {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.0;
        let mut guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.closed = true;
        drop(guard);
        cvar.notify_all();
    }
}

fn spawn_host_input_pipeline(
    mut input_rx: HostInputReceiver,
    mut injector: Box<dyn InputInjector>,
    pointer_counter: Arc<AtomicU64>,
    event_counter: Arc<AtomicU64>,
    mut stop_rx: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<Vec<String>> {
    let mailbox = Arc::new((Mutex::new(HostInputMailbox::default()), Condvar::new()));
    let worker_mailbox = Arc::clone(&mailbox);
    let close_guard = CloseMailboxOnDrop(Arc::clone(&mailbox));

    let injector_worker = tokio::task::spawn_blocking(move || {
        let mut warnings = Vec::new();
        let (lock, cvar) = &*worker_mailbox;
        loop {
            let (next_event, next_pointer, closed) = {
                let mut guard = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                while guard.events.is_empty() && guard.latest_pointer.is_none() && !guard.closed {
                    guard = cvar
                        .wait(guard)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
                let ev = guard.events.pop_front();
                let ptr = if ev.is_none() {
                    guard.latest_pointer.take()
                } else {
                    None
                };
                (ev, ptr, guard.closed)
            };

            if let Some(ev) = next_event {
                event_counter.fetch_add(1, Ordering::Relaxed);
                if let Err(err) = injector.apply_event(&ev.payload) {
                    if warnings.len() < 8 {
                        warnings.push(sanitize_text(&format!(
                            "Host input injection warning: {err}"
                        )));
                    }
                }
                continue;
            }
            if let Some(pos) = next_pointer {
                pointer_counter.fetch_add(1, Ordering::Relaxed);
                if let Err(err) = injector.move_pointer_absolute(pos.x_norm, pos.y_norm) {
                    if warnings.len() < 8 {
                        warnings.push(sanitize_text(&format!(
                            "Host input injection warning: {err}"
                        )));
                    }
                }
                continue;
            }
            if closed {
                break;
            }
        }
        let _ = injector.release_all();
        injector.stop();
        warnings
    });

    tokio::spawn(async move {
        let close_guard = close_guard;
        let mut warnings = Vec::new();
        let (lock, cvar) = &*mailbox;
        loop {
            tokio::select! {
                res = input_rx.recv_input() => {
                    match res {
                        Ok(HostInputEvent::Pointer(pos)) => {
                            // Latest-value-wins coalescing: stale pointer datagrams never queue behind newer positions.
                            let mut guard = lock
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            guard.push_pointer(pos);
                            drop(guard);
                            cvar.notify_one();
                        }
                        Ok(HostInputEvent::Event(ev)) => {
                            let mut guard = lock
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            guard.push_event(ev);
                            drop(guard);
                            cvar.notify_one();
                        }
                        Ok(HostInputEvent::Closed { .. }) => break,
                        Err(err) => {
                            warnings.push(sanitize_text(&format!(
                                "Host input receiver stopped: {err}"
                            )));
                            break;
                        }
                    }
                }
                changed = stop_rx.changed() => {
                    if changed.is_err() || *stop_rx.borrow() {
                        break;
                    }
                }
            }
        }
        drop(close_guard);
        if let Ok(worker_warnings) = injector_worker.await {
            warnings.extend(worker_warnings);
        }
        warnings
    })
}

/// Runs a live host capture -> encode -> QUIC datagram streaming session while concurrently
/// servicing client control messages (`Ping`, `KeyframeRequest`, `SessionEnd`).
///
/// Capture and encoding execute on a dedicated blocking thread (`tokio::task::spawn_blocking`)
/// connected via a bounded channel so the async QUIC transport and control stream stay responsive.
/// Remote input events (if negotiated) are consumed with a [`NoopInputInjector`]; use
/// [`run_host_stream_with_input`] to supply a live or fake [`InputInjector`].
///
/// # Errors
///
/// Returns [`M2Error`] if capture, encoding, or QUIC transport fails unexpectedly.
pub async fn run_host_stream(
    session: HostVideoSession,
    source: Box<dyn FrameSource + Send>,
    encoder: Box<dyn VideoEncoder + Send>,
    video: VideoStreamParams,
    max_frames: u64,
    warnings: Vec<String>,
    shutdown: Option<watch::Receiver<bool>>,
) -> Result<HostRunReport, M2Error> {
    run_host_stream_with_input(
        session,
        source,
        encoder,
        HostStreamRunParams {
            video,
            max_frames,
            warnings,
            quality_profile: QualityProfile::Auto,
            initial_bitrate_kbps: None,
        },
        Box::new(NoopInputInjector::new()),
        shutdown,
    )
    .await
}

/// Parameters controlling a host streaming session run by [`run_host_stream_with_input`].
#[derive(Debug, Clone)]
pub struct HostStreamRunParams {
    /// Active video stream dimensions, frame rate, and encoder metadata.
    pub video: VideoStreamParams,
    /// Maximum frames to send (`0` = stream continuously until client disconnects or shutdown).
    pub max_frames: u64,
    /// Non-fatal warnings accumulated during capture/encoder/injector setup.
    pub warnings: Vec<String>,
    /// Selected visual quality vs. latency profile controlling sharpness restoration thresholds.
    pub quality_profile: QualityProfile,
    /// Optional initial encoder target bitrate in kilobits per second (anchors live ABR when an
    /// explicit `--bitrate-kbps` cap or configured pipeline bitrate is supplied).
    pub initial_bitrate_kbps: Option<u32>,
}

/// Resolves the initial ABR target bitrate (in kbps) for [`run_host_stream_with_input`],
/// honoring `params.initial_bitrate_kbps` when present and falling back to resolution- and
/// profile-scaled [`recommended_bitrate_kbps`].
#[must_use]
pub fn resolve_host_abr_initial_bitrate_kbps(params: &HostStreamRunParams, codec: Codec) -> u32 {
    params
        .initial_bitrate_kbps
        .filter(|&kbps| kbps > 0)
        .unwrap_or_else(|| {
            let base = recommended_bitrate_kbps(
                params.video.width,
                params.video.height,
                params.video.fps.max(1),
                codec,
            );
            let scale = params.quality_profile.bitrate_scale_percent();
            let scaled = (u64::from(base) * u64::from(scale) + 50) / 100;
            u32::try_from(scaled).unwrap_or(base).clamp(4_000, 90_000)
        })
}

#[derive(Default)]
struct LiveCaptureSlot {
    latest: Option<CapturedFrame>,
    closed: bool,
    error: Option<M2Error>,
}

struct RawStreamShutdownGuard {
    stop_flag: Arc<AtomicBool>,
    live_capture_slot: Option<Arc<(Mutex<LiveCaptureSlot>, Condvar)>>,
    disarmed: bool,
}

impl Drop for RawStreamShutdownGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            self.stop_flag.store(true, Ordering::Relaxed);
            if let Some(slot_pair) = &self.live_capture_slot {
                let (lock, cvar) = &**slot_pair;
                let mut guard = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.closed = true;
                drop(guard);
                cvar.notify_all();
            }
        }
    }
}

struct EncodedStreamShutdownGuard {
    stop_flag: Arc<AtomicBool>,
    direct_stop_trigger: Option<Arc<dyn Fn() + Send + Sync>>,
    disarmed: bool,
}

impl Drop for EncodedStreamShutdownGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            self.stop_flag.store(true, Ordering::Relaxed);
            if let Some(stop) = self.direct_stop_trigger.take() {
                let _ = std::thread::Builder::new()
                    .name("qm-host-stop".to_string())
                    .spawn(move || stop());
            }
        }
    }
}

const MAX_RUNTIME_WARNINGS: usize = 8;

fn push_runtime_warning(warnings: &mut Vec<String>, msg: &str) {
    if warnings.len() < MAX_RUNTIME_WARNINGS {
        warnings.push(sanitize_text(msg));
    }
}

fn is_expected_session_end_reason(reason: &str) -> bool {
    let lower = reason.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "" | "stream complete"
            | "max frames reached"
            | "client interrupted"
            | "client closed"
            | "app window closed"
    )
}

fn format_idle_timeout_label(idle_timeout_secs: u64) -> String {
    if idle_timeout_secs == 0 {
        "unlimited".to_string()
    } else {
        format!("{idle_timeout_secs}s")
    }
}

/// Lightweight host-side motion-to-still sharpness restoration tracker backed by
/// [`AdaptiveQualityController`].
///
/// Samples up to ~4,096 evenly-spaced luma pixels per raw frame (O(1) memory and a few microseconds
/// even on 5120x1440 ultrawide displays) and triggers a one-shot sharpness-restoring keyframe once
/// rapid visual motion settles into a still desktop view.
struct SharpnessRestoreTracker {
    controller: Option<AdaptiveQualityController>,
    prev_dims: Option<(u32, u32)>,
    prev_luma: Vec<u8>,
    curr_luma: Vec<u8>,
}

impl SharpnessRestoreTracker {
    fn new(quality_profile: QualityProfile, max_fps: u32) -> Self {
        let controller = if quality_profile == QualityProfile::Auto {
            None
        } else {
            let cfg = quality_profile.to_adaptive_config(12_000, max_fps.max(1));
            AdaptiveQualityController::new(cfg).ok()
        };
        Self {
            controller,
            prev_dims: None,
            prev_luma: Vec::new(),
            curr_luma: Vec::new(),
        }
    }

    fn observe_frame(&mut self, raw: &RawFrame) -> bool {
        let Some(controller) = self.controller.as_mut() else {
            return false;
        };
        let width = raw.dimensions.width as usize;
        let height = raw.dimensions.height as usize;
        let pixel_count = width.saturating_mul(height);
        if pixel_count == 0 {
            return false;
        }

        // Stride so we inspect at most ~4,096 pixels per frame.
        let stride = (pixel_count / 4_096).max(1);
        self.curr_luma.clear();
        match raw.pixel_format {
            PixelFormat::Nv12 => {
                let y_plane_len = pixel_count.min(raw.data.len());
                let y_plane = &raw.data[..y_plane_len];
                let mut idx = 0usize;
                while idx < y_plane.len() {
                    self.curr_luma.push(y_plane[idx]);
                    idx += stride;
                }
            }
            PixelFormat::Bgra8 => {
                let mut idx = 0usize;
                let step = stride.saturating_mul(4);
                while idx + 3 < raw.data.len() {
                    let b = u32::from(raw.data[idx]);
                    let g = u32::from(raw.data[idx + 1]);
                    let r = u32::from(raw.data[idx + 2]);
                    let y = ((2126 * r + 7152 * g + 722 * b) / 10_000) as u8;
                    self.curr_luma.push(y);
                    idx += step;
                }
            }
            PixelFormat::Rgb24 => {
                let mut idx = 0usize;
                let step = stride.saturating_mul(3);
                while idx + 2 < raw.data.len() {
                    let r = u32::from(raw.data[idx]);
                    let g = u32::from(raw.data[idx + 1]);
                    let b = u32::from(raw.data[idx + 2]);
                    let y = ((2126 * r + 7152 * g + 722 * b) / 10_000) as u8;
                    self.curr_luma.push(y);
                    idx += step;
                }
            }
        }

        let dims = (raw.dimensions.width, raw.dimensions.height);
        let motion_score = if self.prev_dims == Some(dims)
            && self.prev_luma.len() == self.curr_luma.len()
            && !self.curr_luma.is_empty()
        {
            let diff_sum: u64 = self
                .prev_luma
                .iter()
                .zip(&self.curr_luma)
                .map(|(&a, &b)| u64::from(a.abs_diff(b)))
                .sum();
            (diff_sum as f64 / (self.curr_luma.len() as f64 * 255.0)).clamp(0.0, 1.0)
        } else {
            0.0
        };

        self.prev_dims = Some(dims);
        std::mem::swap(&mut self.prev_luma, &mut self.curr_luma);

        let target = controller.update(&NetworkFeedback {
            packet_loss_pct: 0.0,
            rtt_ms: 0.0,
            estimated_bandwidth_kbps: None,
            motion_score,
        });
        target.request_sharp_refresh
    }
}

fn maybe_apply_keyframe_request(
    encoder: &mut dyn VideoEncoder,
    keyframe_requested: &AtomicBool,
    keyframe_throttle: &mut KeyframeThrottle,
) -> Result<(), M2Error> {
    if keyframe_requested.swap(false, Ordering::AcqRel)
        && keyframe_throttle.allow_and_record(Instant::now())
    {
        encoder.request_keyframe()?;
    }
    Ok(())
}

/// Runs a live host capture -> encode -> QUIC datagram streaming session while concurrently
/// servicing client control messages and injecting remote M3 input events into `injector`.
///
/// Always calls [`InputInjector::release_all`] and [`InputInjector::stop`] on session exit so no
/// keys or mouse buttons remain stuck on the host.
///
/// # Errors
///
/// Returns [`M2Error`] if capture, encoding, input receiver setup, or QUIC transport fails.
pub async fn run_host_stream_with_input(
    session: HostVideoSession,
    source: Box<dyn FrameSource + Send>,
    encoder: Box<dyn VideoEncoder + Send>,
    params: HostStreamRunParams,
    injector: Box<dyn InputInjector>,
    shutdown: Option<watch::Receiver<bool>>,
) -> Result<HostRunReport, M2Error> {
    run_host_stream_with_input_codec(
        session, source, encoder, params, injector, None, None, shutdown,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_host_stream_with_input_codec(
    mut session: HostVideoSession,
    mut source: Box<dyn FrameSource + Send>,
    mut encoder: Box<dyn VideoEncoder + Send>,
    params: HostStreamRunParams,
    mut injector: Box<dyn InputInjector>,
    codec_override: Option<Codec>,
    close_app_flag: Option<Arc<AtomicBool>>,
    mut shutdown: Option<watch::Receiver<bool>>,
) -> Result<HostRunReport, M2Error> {
    let active_codec = codec_override.unwrap_or(session.negotiated().codec);
    let initial_abr_kbps = resolve_host_abr_initial_bitrate_kbps(&params, active_codec);
    let HostStreamRunParams {
        video,
        max_frames,
        mut warnings,
        quality_profile,
        initial_bitrate_kbps: _,
    } = params;
    let protocol_version = session.negotiated().version.to_string();
    let codec = active_codec.as_str().to_string();
    let input_control_negotiated = session.input_enabled();
    let input_backend = injector.backend_kind().as_str().to_string();
    let pointer_events_received = Arc::new(AtomicU64::new(0));
    let input_events_received = Arc::new(AtomicU64::new(0));

    let (input_stop_tx, input_stop_rx) = watch::channel(false);
    let input_task = if input_control_negotiated {
        let input_rx = session.take_input_receiver()?;
        Some(spawn_host_input_pipeline(
            input_rx,
            injector,
            Arc::clone(&pointer_events_received),
            Arc::clone(&input_events_received),
            input_stop_rx,
        ))
    } else {
        let _ = injector.release_all();
        injector.stop();
        None
    };

    let channel_capacity = if max_frames == 0 {
        HOST_LIVE_PACKET_CHANNEL_CAPACITY
    } else {
        HOST_PACKET_CHANNEL_CAPACITY
    };
    let (tx, mut rx) = mpsc::channel::<Result<EncodedPacket, M2Error>>(channel_capacity);
    let stop_flag = Arc::new(AtomicBool::new(false));
    let keyframe_requested = Arc::new(AtomicBool::new(false));
    let pending_bitrate_kbps = Arc::new(AtomicU32::new(0));

    let (live_capture_slot, capture_worker, encode_worker) = if max_frames == 0 {
        let slot_pair = Arc::new((Mutex::new(LiveCaptureSlot::default()), Condvar::new()));
        let cap_stop = Arc::clone(&stop_flag);
        let cap_slot = Arc::clone(&slot_pair);
        let capture_worker = tokio::task::spawn_blocking(move || {
            let (lock, cvar) = &*cap_slot;
            while !cap_stop.load(Ordering::Relaxed) {
                match source.next_frame() {
                    Ok(captured) => {
                        let mut guard = lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if guard.closed || cap_stop.load(Ordering::Relaxed) {
                            break;
                        }
                        guard.latest = Some(captured);
                        drop(guard);
                        cvar.notify_one();
                    }
                    Err(CaptureError::EndOfStream) => {
                        let mut guard = lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard.closed = true;
                        drop(guard);
                        cvar.notify_all();
                        break;
                    }
                    Err(err) => {
                        let mut guard = lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard.error = Some(M2Error::Capture(err));
                        guard.closed = true;
                        drop(guard);
                        cvar.notify_all();
                        break;
                    }
                }
            }
            source.stop();
            let mut guard = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.closed = true;
            drop(guard);
            cvar.notify_all();
        });

        let enc_stop = Arc::clone(&stop_flag);
        let enc_kf = Arc::clone(&keyframe_requested);
        let enc_pending_bitrate = Arc::clone(&pending_bitrate_kbps);
        let enc_slot = Arc::clone(&slot_pair);
        let enc_fps = video.fps;
        let encode_worker = tokio::task::spawn_blocking(move || {
            let (lock, cvar) = &*enc_slot;
            let mut encode_seq = 0u64;
            let mut keyframe_throttle = KeyframeThrottle::new();
            let mut sharpness_tracker = SharpnessRestoreTracker::new(quality_profile, enc_fps);

            loop {
                let next_item = {
                    let mut guard = lock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    loop {
                        if enc_stop.load(Ordering::Relaxed) {
                            break None;
                        }
                        if let Some(frame) = guard.latest.take() {
                            break Some(Ok(frame));
                        }
                        if let Some(err) = guard.error.take() {
                            break Some(Err(err));
                        }
                        if guard.closed {
                            break None;
                        }
                        guard = cvar
                            .wait(guard)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                    }
                };

                let captured = match next_item {
                    Some(Ok(frame)) => frame,
                    Some(Err(err)) => {
                        let _ = tx.blocking_send(Err(err));
                        return;
                    }
                    None => break,
                };

                let mut raw = match captured_to_raw_frame(captured) {
                    Ok(raw) => raw,
                    Err(err) => {
                        enc_stop.store(true, Ordering::Relaxed);
                        let _ = tx.blocking_send(Err(err));
                        return;
                    }
                };
                // Keep encoded wire sequence numbers contiguous even when capture overwrites an
                // unconsumed older frame in the 1-slot live mailbox.
                raw.sequence = encode_seq;
                encode_seq = encode_seq.saturating_add(1);

                let next_bitrate = enc_pending_bitrate.swap(0, Ordering::AcqRel);
                if next_bitrate > 0 {
                    let _ = encoder.set_bitrate_kbps(next_bitrate);
                }

                if sharpness_tracker.observe_frame(&raw) {
                    enc_kf.store(true, Ordering::Release);
                }

                if let Err(err) =
                    maybe_apply_keyframe_request(&mut *encoder, &enc_kf, &mut keyframe_throttle)
                {
                    enc_stop.store(true, Ordering::Relaxed);
                    let _ = tx.blocking_send(Err(err));
                    return;
                }

                match encoder.encode(&raw) {
                    Ok(packets) => {
                        for packet in packets {
                            if tx.blocking_send(Ok(packet)).is_err() {
                                enc_stop.store(true, Ordering::Relaxed);
                                return;
                            }
                        }
                    }
                    Err(err) => {
                        enc_stop.store(true, Ordering::Relaxed);
                        let _ = tx.blocking_send(Err(M2Error::Media(err)));
                        return;
                    }
                }
            }

            match encoder.finish() {
                Ok(trailing) => {
                    for packet in trailing {
                        if tx.blocking_send(Ok(packet)).is_err() {
                            break;
                        }
                    }
                }
                Err(err) => {
                    let _ = tx.blocking_send(Err(M2Error::Media(err)));
                }
            }
        });

        (Some(slot_pair), Some(capture_worker), encode_worker)
    } else {
        let worker_stop = Arc::clone(&stop_flag);
        let worker_kf = Arc::clone(&keyframe_requested);
        let worker_pending_bitrate = Arc::clone(&pending_bitrate_kbps);
        let worker_fps = video.fps;
        let worker = tokio::task::spawn_blocking(move || {
            let mut captured_count = 0u64;
            let mut keyframe_throttle = KeyframeThrottle::new();
            let mut sharpness_tracker = SharpnessRestoreTracker::new(quality_profile, worker_fps);
            while !worker_stop.load(Ordering::Relaxed) && captured_count < max_frames {
                match source.next_frame() {
                    Ok(captured) => {
                        captured_count = captured_count.saturating_add(1);
                        let raw = match captured_to_raw_frame(captured) {
                            Ok(raw) => raw,
                            Err(err) => {
                                let _ = tx.blocking_send(Err(err));
                                source.stop();
                                return;
                            }
                        };
                        let next_bitrate = worker_pending_bitrate.swap(0, Ordering::AcqRel);
                        if next_bitrate > 0 {
                            let _ = encoder.set_bitrate_kbps(next_bitrate);
                        }
                        if sharpness_tracker.observe_frame(&raw) {
                            worker_kf.store(true, Ordering::Release);
                        }
                        if let Err(err) = maybe_apply_keyframe_request(
                            &mut *encoder,
                            &worker_kf,
                            &mut keyframe_throttle,
                        ) {
                            let _ = tx.blocking_send(Err(err));
                            source.stop();
                            return;
                        }
                        match encoder.encode(&raw) {
                            Ok(packets) => {
                                for packet in packets {
                                    if tx.blocking_send(Ok(packet)).is_err() {
                                        source.stop();
                                        return;
                                    }
                                }
                            }
                            Err(err) => {
                                let _ = tx.blocking_send(Err(M2Error::Media(err)));
                                source.stop();
                                return;
                            }
                        }
                    }
                    Err(CaptureError::EndOfStream) => break,
                    Err(err) => {
                        let _ = tx.blocking_send(Err(M2Error::Capture(err)));
                        source.stop();
                        return;
                    }
                }
            }

            source.stop();
            match encoder.finish() {
                Ok(trailing) => {
                    for packet in trailing {
                        if tx.blocking_send(Ok(packet)).is_err() {
                            break;
                        }
                    }
                }
                Err(err) => {
                    let _ = tx.blocking_send(Err(M2Error::Media(err)));
                }
            }
        });

        (None, None, worker)
    };

    let mut raw_shutdown_guard = RawStreamShutdownGuard {
        stop_flag: Arc::clone(&stop_flag),
        live_capture_slot: live_capture_slot.as_ref().map(Arc::clone),
        disarmed: false,
    };

    let mut frames_sent = 0u64;
    let mut datagrams_sent = 0u64;
    let keyframe_requests_handled = Arc::new(AtomicU64::new(0));
    let network_keyframe_requests = Arc::new(AtomicU64::new(0));
    let client_ended = Arc::new(AtomicBool::new(false));
    let control_ended_notify = Arc::new(Notify::new());
    let control_warnings = Arc::new(Mutex::new(Vec::<String>::new()));
    let (control_stop_tx, mut control_stop_rx) = watch::channel(false);
    let control_task = session.take_control_session().map(|mut ctrl_session| {
        let kf_handled = Arc::clone(&keyframe_requests_handled);
        let net_kf_reqs = Arc::clone(&network_keyframe_requests);
        let ctrl_stop_flag = Arc::clone(&stop_flag);
        let ctrl_client_ended = Arc::clone(&client_ended);
        let ctrl_ended_notify = Arc::clone(&control_ended_notify);
        let ctrl_warnings = Arc::clone(&control_warnings);
        let ctrl_kf_flag = Arc::clone(&keyframe_requested);
        let ctrl_close_app_flag = close_app_flag.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    changed = control_stop_rx.changed() => {
                        if changed.is_err() || *control_stop_rx.borrow() {
                            break;
                        }
                    }
                    ctrl = ctrl_session.handle_control_once() => {
                        match ctrl {
                            Ok(HostControlEvent::KeyframeRequested { reason, .. }) => {
                                kf_handled.fetch_add(1, Ordering::Relaxed);
                                if reason == KeyframeRequestReason::PacketLoss {
                                    net_kf_reqs.fetch_add(1, Ordering::Relaxed);
                                }
                                ctrl_kf_flag.store(true, Ordering::Release);
                            }
                            Ok(HostControlEvent::Other(ControlMessage::AppsEnvelope {
                                version: 1,
                                tlvs,
                            })) => {
                                if tlvs.iter().any(crate::apps_cli::is_close_app_request) {
                                    if let Some(flag) = ctrl_close_app_flag.as_ref() {
                                        flag.store(true, Ordering::Release);
                                        ctrl_client_ended.store(true, Ordering::Release);
                                        ctrl_stop_flag.store(true, Ordering::Relaxed);
                                        ctrl_ended_notify.notify_one();
                                        break;
                                    }
                                }
                            }
                            Ok(HostControlEvent::SessionEnded { reason })
                            | Ok(HostControlEvent::Other(ControlMessage::SessionCancel {
                                reason,
                            })) => {
                                let clean = sanitize_text(&reason);
                                eprintln!("Host session ended by client: {clean}");
                                if !is_expected_session_end_reason(&clean) {
                                    let mut guard = ctrl_warnings
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    push_runtime_warning(
                                        &mut guard,
                                        &format!("Client ended session: {clean}"),
                                    );
                                }
                                ctrl_client_ended.store(true, Ordering::Release);
                                ctrl_stop_flag.store(true, Ordering::Relaxed);
                                ctrl_ended_notify.notify_one();
                                break;
                            }
                            Ok(HostControlEvent::PingReplied { .. }
                                | HostControlEvent::NackRequested { .. }
                                | HostControlEvent::Other(_)) => {}
                            Err(err) => {
                                let clean = sanitize_text(&err.to_string());
                                eprintln!("Host session ended (control stream): {clean}");
                                if !matches!(err, TransportError::SessionEnded(_)) {
                                    let mut guard = ctrl_warnings
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    push_runtime_warning(
                                        &mut guard,
                                        &format!("Host control stream ended: {clean}"),
                                    );
                                }
                                ctrl_client_ended.store(true, Ordering::Release);
                                ctrl_stop_flag.store(true, Ordering::Relaxed);
                                ctrl_ended_notify.notify_one();
                                break;
                            }
                        }
                    }
                }
            }
            ctrl_session
        })
    });
    let mut worker_error: Option<M2Error> = None;
    let mut live_abr = if max_frames == 0 {
        Some(LiveHostAbrState::new(
            initial_abr_kbps,
            session.transport_stats(),
        ))
    } else {
        None
    };
    let mut abr_tick = tokio::time::interval(HOST_ABR_INTERVAL);
    abr_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    abr_tick.tick().await;

    loop {
        if client_ended.load(Ordering::Acquire) {
            break;
        }
        tokio::select! {
            maybe_pkt = rx.recv() => {
                match maybe_pkt {
                    Some(Ok(packet)) => {
                        match session.send_video_packet_paced(&packet).await {
                            Ok(dgrams) => {
                                frames_sent = frames_sent.saturating_add(1);
                                datagrams_sent = datagrams_sent.saturating_add(dgrams as u64);
                            }
                            Err(err) if !err.is_connection_lost() => {
                                push_runtime_warning(
                                    &mut warnings,
                                    &format!(
                                        "Transient video datagram send error (skipping frame): {err}"
                                    ),
                                );
                                keyframe_requested.store(true, Ordering::Release);
                            }
                            Err(err) => {
                                let clean = sanitize_text(&err.to_string());
                                eprintln!("Host session ended (video transport): {clean}");
                                if !matches!(err, TransportError::SessionEnded(_)) {
                                    push_runtime_warning(
                                        &mut warnings,
                                        &format!("Host video transport ended: {clean}"),
                                    );
                                }
                                client_ended.store(true, Ordering::Release);
                                stop_flag.store(true, Ordering::Relaxed);
                                break;
                            }
                        }
                    }
                    Some(Err(err)) => {
                        stop_flag.store(true, Ordering::Relaxed);
                        worker_error = Some(err);
                        break;
                    }
                    None => break,
                }
            }
            () = control_ended_notify.notified() => {
                break;
            }
            _ = abr_tick.tick(), if live_abr.is_some() => {
                if let Some(abr) = live_abr.as_mut() {
                    let stats = session.transport_stats();
                    if let Some((prev_kbps, next_kbps, loss_pct, delta_kf)) =
                        abr.update(stats, network_keyframe_requests.load(Ordering::Relaxed))
                    {
                        let rtt_ms = stats.rtt.as_secs_f64() * 1000.0;
                        eprintln!(
                            "Host ABR bitrate adjusted (raw): {prev_kbps} -> {next_kbps} kbps (loss={loss_pct:.1}%, net_kf_req={delta_kf}, rtt={rtt_ms:.1}ms)"
                        );
                        pending_bitrate_kbps.store(next_kbps, Ordering::Release);
                        if next_kbps > prev_kbps && next_kbps >= abr.max_bitrate_kbps {
                            keyframe_requested.store(true, Ordering::Release);
                        }
                    }
                }
            }
            () = wait_for_shutdown(&mut shutdown) => {
                stop_flag.store(true, Ordering::Relaxed);
                break;
            }
        }
    }

    raw_shutdown_guard.disarmed = true;
    stop_flag.store(true, Ordering::Relaxed);
    if let Some(slot_pair) = &live_capture_slot {
        let (lock, cvar) = &**slot_pair;
        let mut guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.closed = true;
        drop(guard);
        cvar.notify_all();
    }
    drop(rx);
    let _ = encode_worker.await;
    if let Some(capture_worker) = capture_worker {
        let _ = capture_worker.await;
    }

    if let Some(err) = worker_error {
        let _ = control_stop_tx.send(true);
        if let Some(handle) = control_task {
            if let Ok(mut ctrl) = handle.await {
                let _ = ctrl.send_session_end("host pipeline error").await;
            }
        }
        let _ = input_stop_tx.send(true);
        session.close();
        if let Some(handle) = input_task {
            let _ = handle.await;
        }
        return Err(err);
    }

    if !client_ended.load(Ordering::Acquire) {
        // Allow trailing unreliable video datagrams to arrive before sending reliable SessionEnd.
        let drain_deadline =
            tokio::time::Instant::now() + Duration::from_millis(HOST_PRE_END_DRAIN_MS);
        tokio::select! {
            () = tokio::time::sleep_until(drain_deadline) => {}
            () = control_ended_notify.notified() => {}
        }
    }

    let _ = control_stop_tx.send(true);
    let recovered_control = if let Some(handle) = control_task {
        handle.await.ok()
    } else {
        None
    };

    {
        let extra = control_warnings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for warning in extra.iter() {
            push_runtime_warning(&mut warnings, warning);
        }
    }

    if !client_ended.load(Ordering::Acquire) {
        if let Some(mut ctrl) = recovered_control {
            let _ = ctrl.send_session_end("stream complete").await;
            let close_deadline =
                tokio::time::Instant::now() + Duration::from_millis(HOST_POST_END_CLOSE_WAIT_MS);
            loop {
                tokio::select! {
                    () = tokio::time::sleep_until(close_deadline) => break,
                    res = ctrl.handle_control_once() => {
                        match res {
                            Ok(HostControlEvent::PingReplied { .. }
                            | HostControlEvent::NackRequested { .. }
                            | HostControlEvent::Other(_)) => {}
                            Ok(HostControlEvent::KeyframeRequested { .. }) => {
                                keyframe_requests_handled.fetch_add(1, Ordering::Relaxed);
                            }
                            Ok(HostControlEvent::SessionEnded { .. }) | Err(_) => break,
                        }
                    }
                }
            }
        }
    }

    let rtt_ms = session.rtt().as_secs_f64() * 1000.0;
    let _ = input_stop_tx.send(true);
    session.close();

    if let Some(handle) = input_task {
        if let Ok(input_warnings) = handle.await {
            warnings.extend(input_warnings);
        }
    }

    Ok(HostRunReport {
        schema_version: SCHEMA_VERSION,
        platform: current_platform_id(),
        protocol_version,
        codec,
        encoder_backend: video.encoder_backend.as_str().to_string(),
        hardware_accelerated: video.hardware_accelerated,
        width: video.width,
        height: video.height,
        target_fps: video.fps,
        frames_sent,
        datagrams_sent,
        keyframe_requests_handled: keyframe_requests_handled.load(Ordering::Relaxed),
        rtt_ms,
        input_control_negotiated,
        input_backend,
        pointer_events_received: pointer_events_received.load(Ordering::Relaxed),
        input_events_received: input_events_received.load(Ordering::Relaxed),
        warnings,
    })
}

/// Computes the host H.264 IDR keyframe interval in frames, capped at 60 frames
/// (1.0 s maximum IDR recovery window at 60 FPS, avoiding excessive keyframe bursts).
#[must_use]
pub fn host_keyframe_interval(fps: u32) -> u32 {
    fps.clamp(1, 60)
}

/// Computes the GOP size (frames between periodic IDR keyframes) for live direct-encoded
/// capture pipelines (macOS VideoToolbox, Wayland PipeWire, and isolated X11 kiosk).
///
/// Live interactive sessions use a 10-second periodic GOP (`300..=600` frames) because
/// Quickmote recovers packet loss reactively via NACK, XOR FEC, and on-demand
/// `KeyframeRequest` PLIs; avoiding forced 2-second IDR bursts eliminates periodic 40-50 ms
/// frame hitches over Wi-Fi. Bounded test/benchmark runs keep a shorter 2-second GOP.
#[must_use]
pub fn direct_encoded_gop_size(fps: u32, bounded_capture: bool) -> u32 {
    if bounded_capture {
        fps.saturating_mul(2).clamp(60, 180)
    } else {
        fps.saturating_mul(10).clamp(300, 600)
    }
}

/// Returns `true` when the client should stream compressed `QM2H` H.264 Access Units directly to
/// the native macOS viewer (`QuickmoteViewer`) for in-process VideoToolbox decoding instead of
/// spawning a client-side FFmpeg decoder subprocess.
#[must_use]
pub const fn should_use_native_h264_passthrough(
    render: RenderSinkChoice,
    decoder: DecoderChoice,
    is_macos: bool,
) -> bool {
    is_macos
        && matches!(
            render,
            RenderSinkChoice::MacOsWindow | RenderSinkChoice::StdioPipe
        )
        && matches!(decoder, DecoderChoice::Auto | DecoderChoice::VideoToolbox)
}

/// Returns `true` when the client should forward compressed `QM2H` H.264/HEVC Access Units
/// directly to the native viewer process (macOS VideoToolbox or Linux GTK4 GStreamer) instead of
/// running a separate client-side FFmpeg decoder subprocess.
#[must_use]
pub const fn should_use_encoded_passthrough(
    render: RenderSinkChoice,
    decoder: DecoderChoice,
    is_macos: bool,
    linux_gst_available: bool,
) -> bool {
    if should_use_native_h264_passthrough(render, decoder, is_macos) {
        return true;
    }
    !is_macos
        && linux_gst_available
        && matches!(render, RenderSinkChoice::LinuxWindow)
        && matches!(decoder, DecoderChoice::Auto)
}

/// Maps discovered Linux GStreamer hardware decoder capability identifiers (`"gst-nvdec"`,
/// `"gst-vaapi"`, `"gst-vulkan"`) to the truthful [`DecoderBackendKind`] reported in the viewer
/// telemetry HUD for `QM2H` passthrough sessions.
#[must_use]
pub fn select_linux_passthrough_decoder_backend(gst_hw_decoders: &[String]) -> DecoderBackendKind {
    if gst_hw_decoders.iter().any(|cap| cap == "gst-nvdec") {
        DecoderBackendKind::Nvdec
    } else if gst_hw_decoders
        .iter()
        .any(|cap| cap == "gst-vaapi" || cap == "gst-vulkan")
    {
        DecoderBackendKind::VaApi
    } else {
        DecoderBackendKind::SoftwareH264
    }
}

/// Parses `tailscale status --json` output to determine whether the peer owning `remote_ip`
/// currently has a direct WireGuard endpoint (`Some(true)`) or is relayed via DERP (`Some(false)`).
///
/// Returns `None` when JSON parsing fails, Tailscale is not running, or the matching peer has
/// neither direct nor relay metadata populated. Never stores or emits IP addresses or hostnames.
#[must_use]
pub fn parse_tailscale_peer_direct(raw_json: &str, remote_ip: IpAddr) -> Option<bool> {
    let root = parse_json(raw_json).ok()?;
    let backend_state = root.get("BackendState").and_then(|v| v.as_str())?;
    if backend_state != "Running" {
        return None;
    }

    let peers = root.get("Peer").and_then(|v| v.as_object())?;
    for (_, peer_val) in peers {
        let Some(ips) = peer_val.get("TailscaleIPs").and_then(|v| v.as_array()) else {
            continue;
        };
        let matches_peer = ips
            .iter()
            .filter_map(|v| v.as_str())
            .filter_map(|s| s.parse::<IpAddr>().ok())
            .any(|ip| ip == remote_ip);
        if !matches_peer {
            continue;
        }

        let has_direct_addr = peer_val
            .get("CurAddr")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty());
        if has_direct_addr {
            return Some(true);
        }

        let has_relay = peer_val
            .get("Relay")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty());
        if has_relay {
            return Some(false);
        }

        return None;
    }

    None
}

/// Resolves the canonical network path label for `remote` given an optional Tailscale peer
/// directness probe result.
///
/// Loopback peers always classify as `"loopback"`. Tailscale peers classify as
/// `"tailscale-direct"`, `"tailscale-relayed"`, or `"tailscale"` when status lookup is
/// unavailable or inconclusive.
#[must_use]
pub fn resolve_network_path_label(remote: SocketAddr, tailscale_direct: Option<bool>) -> String {
    match classify_network_path(remote, tailscale_direct) {
        NetworkPathKind::Loopback => NetworkPathKind::Loopback.as_str().to_string(),
        NetworkPathKind::TailscaleDirect => NetworkPathKind::TailscaleDirect.as_str().to_string(),
        NetworkPathKind::TailscaleRelayed => NetworkPathKind::TailscaleRelayed.as_str().to_string(),
        NetworkPathKind::Unknown => {
            if is_tailscale_ip(remote.ip()) {
                "tailscale".to_string()
            } else {
                NetworkPathKind::Unknown.as_str().to_string()
            }
        }
    }
}

fn run_tailscale_status_json() -> Option<String> {
    let run_cmd = |program: &str| {
        let mut cmd = Command::new(program);
        cmd.env("TAILSCALE_BE_CLI", "1").args(["status", "--json"]);
        crate::m6_mvp::run_command_with_timeout(&mut cmd, TAILSCALE_STATUS_PROBE_TIMEOUT)
    };

    match run_cmd("tailscale") {
        Ok(out) if out.status.success() => return String::from_utf8(out.stdout).ok(),
        Ok(_) => return None,
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => return None,
        Err(_) => {}
    }

    if cfg!(target_os = "macos") {
        if let Ok(out) = run_cmd(MACOS_TAILSCALE_APP_CLI) {
            if out.status.success() {
                return String::from_utf8(out.stdout).ok();
            }
        }
    }

    None
}

fn probe_tailscale_peer_direct(remote_ip: IpAddr) -> Option<bool> {
    let raw_json = run_tailscale_status_json()?;
    parse_tailscale_peer_direct(&raw_json, remote_ip)
}

async fn detect_network_path_label(remote: SocketAddr) -> String {
    if !is_tailscale_ip(remote.ip()) {
        return resolve_network_path_label(remote, None);
    }

    let remote_ip = remote.ip();
    let probe_res = tokio::time::timeout(
        TAILSCALE_STATUS_PROBE_TIMEOUT + Duration::from_millis(250),
        tokio::task::spawn_blocking(move || probe_tailscale_peer_direct(remote_ip)),
    )
    .await;

    let direct = match probe_res {
        Ok(Ok(value)) => value,
        _ => None,
    };

    resolve_network_path_label(remote, direct)
}

fn lock_metrics(
    metrics: &Arc<Mutex<ClientVideoMetricsCollector>>,
) -> MutexGuard<'_, ClientVideoMetricsCollector> {
    metrics
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

enum ClientDecodeStage {
    Decode(Box<dyn VideoDecoder>),
    EncodedPassthrough {
        backend: DecoderBackendKind,
        dimensions: VideoDimensions,
    },
}

impl ClientDecodeStage {
    fn backend(&self) -> DecoderBackendKind {
        match self {
            Self::Decode(decoder) => decoder.backend(),
            Self::EncodedPassthrough { backend, .. } => *backend,
        }
    }

    fn is_hardware(&self) -> bool {
        match self {
            Self::Decode(decoder) => decoder.is_hardware(),
            Self::EncodedPassthrough { backend, .. } => backend.is_hardware(),
        }
    }
}

/// Poll only an unbuffered descriptor. A buffered Stdin below poll can prefetch
/// the body of a resize or click and leave it waiting for the next event.
#[cfg(unix)]
struct StoppableFdReader {
    inner: std::fs::File,
    stop: Arc<AtomicBool>,
}

#[cfg(unix)]
impl StoppableFdReader {
    fn new(input: impl Into<std::os::fd::OwnedFd>, stop: Arc<AtomicBool>) -> Self {
        Self {
            inner: std::fs::File::from(input.into()),
            stop,
        }
    }
}

#[cfg(unix)]
#[repr(C)]
struct PosixPollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

#[cfg(all(unix, target_os = "macos"))]
type PosixNfds = u32;
#[cfg(all(unix, not(target_os = "macos")))]
type PosixNfds = usize;

#[cfg(unix)]
extern "C" {
    fn poll(fds: *mut PosixPollFd, nfds: PosixNfds, timeout: i32) -> i32;
}

#[cfg(unix)]
impl Read for StoppableFdReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        use std::os::fd::AsRawFd;
        const POLLIN: i16 = 0x0001;
        loop {
            if self.stop.load(Ordering::Acquire) {
                return Ok(0);
            }
            let mut pfd = PosixPollFd {
                fd: self.inner.as_raw_fd(),
                events: POLLIN,
                revents: 0,
            };
            // SAFETY: `pfd` points to a single valid `PosixPollFd` for the duration of `poll(2)`.
            let rc = unsafe { poll(&mut pfd, 1, 25) };
            if rc > 0 {
                if self.stop.load(Ordering::Acquire) {
                    return Ok(0);
                }
                return self.inner.read(buf);
            }
            if rc == 0 {
                continue;
            }
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
    }
}

struct ClientInputBridge {
    resize_rx: Option<watch::Receiver<Option<(u16, u16)>>>,
    close_rx: Option<watch::Receiver<bool>>,
    close_requested: Arc<AtomicBool>,
    reader_done: Arc<Notify>,
    reader_finished: Arc<AtomicBool>,
    stop_tx: watch::Sender<bool>,
    reader_stop: Arc<AtomicBool>,
    events_sent: Arc<AtomicU64>,
    warnings: Arc<Mutex<Vec<String>>>,
    sender_task: tokio::task::JoinHandle<()>,
    reader_handle: Option<std::thread::JoinHandle<()>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClientInputDirection {
    MacToLinux { app_resize: bool },
    LinuxToMac { app_resize: bool },
}

impl ClientInputBridge {
    #[cfg(unix)]
    fn start_fd(
        input_reader: impl Into<std::os::fd::OwnedFd>,
        input_sender: ClientInputSender,
        mode: InputModeChoice,
        direction: ClientInputDirection,
    ) -> Self {
        let reader_stop = Arc::new(AtomicBool::new(false));
        let wrapped = StoppableFdReader::new(input_reader, Arc::clone(&reader_stop));
        // Buffer above poll, so bytes already read with the header are immediately
        // available even if no more pointer or keyboard events follow.
        Self::start_with_stop(
            std::io::BufReader::new(wrapped),
            reader_stop,
            input_sender,
            mode,
            direction,
        )
    }

    #[cfg(not(unix))]
    fn start_fd<R: Read + Send + 'static>(
        input_reader: R,
        input_sender: ClientInputSender,
        mode: InputModeChoice,
        direction: ClientInputDirection,
    ) -> Self {
        Self::start_with_stop(
            input_reader,
            Arc::new(AtomicBool::new(false)),
            input_sender,
            mode,
            direction,
        )
    }

    fn start_with_stop<R: Read + Send + 'static>(
        mut input_reader: R,
        reader_stop: Arc<AtomicBool>,
        mut input_sender: ClientInputSender,
        mode: InputModeChoice,
        direction: ClientInputDirection,
    ) -> Self {
        let (event_tx, mut event_rx) = mpsc::channel::<(u64, Vec<InputEventPayload>)>(256);
        let (resize_tx, resize_rx) = watch::channel(None);
        let (close_tx, close_rx) = watch::channel(false);
        let close_requested = Arc::new(AtomicBool::new(false));
        let reader_close_requested = Arc::clone(&close_requested);
        let reader_done = Arc::new(Notify::new());
        let reader_done_signal = Arc::clone(&reader_done);
        let reader_finished = Arc::new(AtomicBool::new(false));
        let reader_finished_signal = Arc::clone(&reader_finished);
        let pointer_sender = input_sender.pointer_sender();
        let (stop_tx, mut stop_rx) = watch::channel(false);
        let events_sent = Arc::new(AtomicU64::new(0));
        let reader_sent_counter = Arc::clone(&events_sent);
        let sent_counter = Arc::clone(&events_sent);
        let warnings = Arc::new(Mutex::new(Vec::new()));
        let reader_warnings = Arc::clone(&warnings);
        let thread_stop = Arc::clone(&reader_stop);

        let key_mode = match mode {
            InputModeChoice::AutoTranslate => KeyMappingMode::AutoTranslate,
            InputModeChoice::Physical => KeyMappingMode::Physical,
        };
        let linux_key_mode = match mode {
            InputModeChoice::AutoTranslate => LinuxKeyMappingMode::AutoTranslate,
            InputModeChoice::Physical => LinuxKeyMappingMode::Physical,
        };

        let reader_handle = std::thread::spawn(move || {
            let mut mac_translator = InputTranslator::new(key_mode);
            let mut linux_translator = LinuxToMacInputTranslator::new(linux_key_mode);
            while !thread_stop.load(Ordering::Acquire) {
                match read_next_viewer_input(&mut input_reader) {
                    Ok(Some(msg)) => {
                        if thread_stop.load(Ordering::Acquire) {
                            break;
                        }
                        let translated = match direction {
                            ClientInputDirection::MacToLinux { .. } => {
                                translate_viewer_input(msg, &mut mac_translator)
                            }
                            ClientInputDirection::LinuxToMac { .. } => {
                                translate_linux_viewer_input(msg, &mut linux_translator)
                            }
                        };
                        match translated {
                            TranslatedViewerInput::AppResize(w, h) => {
                                let _ = resize_tx.send(Some((w, h)));
                            }
                            TranslatedViewerInput::AppClose => {
                                reader_close_requested.store(true, Ordering::Release);
                                let _ = close_tx.send(true);
                            }
                            TranslatedViewerInput::Pointer(pos) => {
                                // Zero-hop fast path: send pointer datagrams directly on Quinn without
                                // routing through a mutex or Tokio task wakeup.
                                if pointer_sender
                                    .send_pointer_position(pos.x_norm, pos.y_norm, pos.client_ts_us)
                                    .is_ok()
                                {
                                    reader_sent_counter.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                            TranslatedViewerInput::Events {
                                client_ts_us,
                                payloads,
                            } => {
                                if thread_stop.load(Ordering::Acquire)
                                    || event_tx.blocking_send((client_ts_us, payloads)).is_err()
                                {
                                    break;
                                }
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        if !thread_stop.load(Ordering::Acquire) {
                            let mut guard = reader_warnings
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            guard.push(sanitize_text(&format!(
                                "Viewer input pipe reader stopped on protocol error: {err}"
                            )));
                        }
                        break;
                    }
                }
            }
            reader_finished_signal.store(true, Ordering::Release);
            reader_done_signal.notify_waiters();
        });

        let sender_task = tokio::spawn(async move {
            let mut event_seq = 1u64;
            loop {
                tokio::select! {
                    biased;
                    maybe_events = event_rx.recv() => {
                        let Some((client_ts_us, payloads)) = maybe_events else {
                            break;
                        };
                        for payload in payloads {
                            let ev = InputEvent {
                                sequence: event_seq,
                                client_ts_us,
                                payload,
                            };
                            event_seq = event_seq.saturating_add(1);
                            if input_sender.send_input_event(&ev).await.is_ok() {
                                sent_counter.fetch_add(1, Ordering::Relaxed);
                            } else {
                                input_sender.finish();
                                return;
                            }
                        }
                    }
                    changed = stop_rx.changed() => {
                        if changed.is_err() || *stop_rx.borrow() {
                            break;
                        }
                    }
                }
            }

            let release = InputEvent {
                sequence: event_seq,
                client_ts_us: 0,
                payload: InputEventPayload::ReleaseAll,
            };
            let _ = input_sender.send_input_event(&release).await;
            input_sender.finish();
        });

        Self {
            resize_rx: matches!(
                direction,
                ClientInputDirection::MacToLinux { app_resize: true }
                    | ClientInputDirection::LinuxToMac { app_resize: true }
            )
            .then_some(resize_rx),
            close_rx: Some(close_rx),
            close_requested,
            reader_done,
            reader_finished,
            stop_tx,
            reader_stop,
            events_sent,
            warnings,
            sender_task,
            reader_handle: Some(reader_handle),
        }
    }

    fn events_sent_counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.events_sent)
    }

    async fn wait_for_close_drain(&self, timeout: Duration) -> bool {
        if self.close_requested.load(Ordering::Acquire) {
            return true;
        }
        if !self.reader_finished.load(Ordering::Acquire) {
            let notified = self.reader_done.notified();
            if !self.reader_finished.load(Ordering::Acquire) {
                let _ = tokio::time::timeout(timeout, notified).await;
            }
        }
        self.close_requested.load(Ordering::Acquire)
    }

    fn signal_stop(&self) {
        self.reader_stop.store(true, Ordering::Release);
        let _ = self.stop_tx.send(true);
    }

    async fn stop(mut self) -> Vec<String> {
        self.signal_stop();
        let _ = tokio::time::timeout(Duration::from_millis(200), self.sender_task).await;
        if let Some(handle) = self.reader_handle.take() {
            let _ = tokio::time::timeout(
                Duration::from_millis(500),
                tokio::task::spawn_blocking(move || {
                    let _ = handle.join();
                }),
            )
            .await;
        }
        self.warnings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

fn spawn_macos_window_with_input(
    config: &ClientCliConfig,
    window_title: Option<&str>,
    session: &mut ClientVideoSession,
    input_active: bool,
    app_resize: bool,
) -> Result<(MacOsWindowSink, Option<ClientInputBridge>), M2Error> {
    let touchpad_passthrough = input_active
        && session
            .negotiated()
            .active_features
            .contains(FeatureFlags::TOUCHPAD_MULTITOUCH);
    let hide_local_cursor = !session.client_cursor_enabled();
    let mut mac_sink = MacOsWindowSink::spawn_viewer(
        config.lang.as_str(),
        window_title,
        config.viewer_bin.as_deref(),
        input_active,
        config.input_mode.as_str(),
        touchpad_passthrough,
        hide_local_cursor,
        session
            .negotiated()
            .active_features
            .contains(FeatureFlags::APPS_SESSION),
        app_resize,
    )?;
    let input_bridge = if input_active {
        if let Some(stdout) = mac_sink.take_input_stdout() {
            let sender = session.take_input_sender()?;
            Some(ClientInputBridge::start_fd(
                stdout,
                sender,
                config.input_mode,
                ClientInputDirection::MacToLinux { app_resize },
            ))
        } else {
            None
        }
    } else {
        None
    };
    Ok((mac_sink, input_bridge))
}

fn spawn_stdio_pipe_with_input(
    config: &ClientCliConfig,
    session: &mut ClientVideoSession,
    input_active: bool,
    app_resize: bool,
) -> Result<(PipeViewerSink<std::io::Stdout>, Option<ClientInputBridge>), M2Error> {
    let touchpad_passthrough = input_active
        && session
            .negotiated()
            .active_features
            .contains(FeatureFlags::TOUCHPAD_MULTITOUCH);
    let client_cursor = session.client_cursor_enabled();
    eprintln!(
        "QUICKMOTE_CLIENT_EVENT negotiated input={} touchpad={} client_cursor={} app_resize={app_resize}",
        input_active, touchpad_passthrough, client_cursor
    );
    let sink = PipeViewerSink::new(std::io::stdout());
    let input_bridge = if input_active {
        let sender = session.take_input_sender()?;
        #[cfg(unix)]
        let reader = {
            use std::os::fd::AsFd;
            std::io::stdin().as_fd().try_clone_to_owned()?
        };
        #[cfg(not(unix))]
        let reader = std::io::stdin();
        Some(ClientInputBridge::start_fd(
            reader,
            sender,
            config.input_mode,
            ClientInputDirection::MacToLinux { app_resize },
        ))
    } else {
        None
    };
    Ok((sink, input_bridge))
}

fn spawn_linux_window_with_input(
    config: &ClientCliConfig,
    window_title: Option<&str>,
    session: &mut ClientVideoSession,
    input_active: bool,
    app_resize: bool,
    clipboard: Option<crate::viewer_clipboard::ViewerClipboard>,
) -> Result<(LinuxWindowSink, Option<ClientInputBridge>), M2Error> {
    eprintln!("QUICKMOTE_CLIENT_EVENT ready input={input_active}");
    let hide_local_cursor = !session.client_cursor_enabled();
    let mut linux_sink = LinuxWindowSink::spawn_viewer(
        config.lang.as_str(),
        window_title,
        config.viewer_bin.as_deref(),
        input_active,
        config.input_mode.as_str(),
        hide_local_cursor,
        session
            .negotiated()
            .active_features
            .contains(FeatureFlags::APPS_SESSION),
        app_resize,
        clipboard,
    )?;
    let input_bridge = if input_active {
        if let Some(stdout) = linux_sink.take_input_stdout() {
            let sender = session.take_input_sender()?;
            Some(ClientInputBridge::start_fd(
                stdout,
                sender,
                config.input_mode,
                ClientInputDirection::LinuxToMac { app_resize },
            ))
        } else {
            None
        }
    } else {
        None
    };
    Ok((linux_sink, input_bridge))
}

struct ClientStreamOptions<'a> {
    mode: &'a str,
    max_frames: u64,
    warnings: Vec<String>,
    shutdown: Option<watch::Receiver<bool>>,
    input_bridge: Option<ClientInputBridge>,
    override_codec: Option<Codec>,
    override_video_params: Option<VideoStreamParams>,
}

pub async fn run_client_stream(
    session: ClientVideoSession,
    decoder: Box<dyn VideoDecoder>,
    sink: Box<dyn FrameSink>,
    mode: &str,
    max_frames: u64,
    warnings: Vec<String>,
    shutdown: Option<watch::Receiver<bool>>,
) -> Result<M2SessionReport, M2Error> {
    run_client_stream_inner(
        session,
        ClientDecodeStage::Decode(decoder),
        sink,
        ClientStreamOptions {
            mode,
            max_frames,
            warnings,
            shutdown,
            input_bridge: None,
            override_codec: None,
            override_video_params: None,
        },
    )
    .await
}

/// Runs a live client QUIC receive -> compressed `QM2H` H.264 passthrough loop without spawning a
/// client-side FFmpeg decoder subprocess.
///
/// Reassembled H.264 Access Units are forwarded directly to `sink.present_encoded(...)` on a
/// dedicated blocking consumer thread so `QuickmoteViewer` can decode them in-process via Apple
/// VideoToolbox.
///
/// # Errors
///
/// Returns [`M2Error`] if `sink` does not support `QM2H` passthrough, dimensions are invalid, or
/// QUIC transport / sink presentation fails.
pub async fn run_client_passthrough_stream(
    session: ClientVideoSession,
    sink: Box<dyn FrameSink>,
    decoder_backend: DecoderBackendKind,
    mode: &str,
    max_frames: u64,
    warnings: Vec<String>,
    shutdown: Option<watch::Receiver<bool>>,
) -> Result<M2SessionReport, M2Error> {
    if !sink.supports_encoded_h264() {
        return Err(M2Error::Sink(format!(
            "sink `{}` does not support compressed QM2H H.264 passthrough",
            sink.name()
        )));
    }
    let dimensions =
        VideoDimensions::new(session.video_params().width, session.video_params().height)?;
    run_client_stream_inner(
        session,
        ClientDecodeStage::EncodedPassthrough {
            backend: decoder_backend,
            dimensions,
        },
        sink,
        ClientStreamOptions {
            mode,
            max_frames,
            warnings,
            shutdown,
            input_bridge: None,
            override_codec: None,
            override_video_params: None,
        },
    )
    .await
}

struct ConsumerWorkerContext {
    decode_stage: ClientDecodeStage,
    sink: Box<dyn FrameSink>,
    video_params: VideoStreamParams,
    codec: Codec,
    decoder_backend: DecoderBackendKind,
    network_path: String,
    started: Instant,
    max_frames: u64,
    metrics: Arc<Mutex<ClientVideoMetricsCollector>>,
    cancel: Arc<AtomicBool>,
    hit_limit: Arc<AtomicBool>,
    done: Arc<Notify>,
    input_enabled: Option<bool>,
    input_events_sent: Option<Arc<AtomicU64>>,
    nack_requests_sent: Arc<AtomicU64>,
    nack_recovered_frames: Arc<AtomicU64>,
    fec_recovered_frames: Arc<AtomicU64>,
    end_reason: Arc<Mutex<Option<String>>>,
}

struct RollingRateWindow {
    window: Duration,
    started_at: Instant,
    entries: VecDeque<(Instant, u64)>,
    total_bytes: u64,
}

impl RollingRateWindow {
    fn new(started_at: Instant, window: Duration) -> Self {
        Self {
            window,
            started_at,
            entries: VecDeque::new(),
            total_bytes: 0,
        }
    }

    fn record(&mut self, now: Instant, bytes: u64) {
        self.entries.push_back((now, bytes));
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.prune(now);
    }

    fn prune(&mut self, now: Instant) {
        while let Some(&(ts, bytes)) = self.entries.front() {
            if now.saturating_duration_since(ts) > self.window {
                self.entries.pop_front();
                self.total_bytes = self.total_bytes.saturating_sub(bytes);
            } else {
                break;
            }
        }
    }

    fn rates(&mut self, now: Instant) -> (f64, f64) {
        self.prune(now);
        if self.entries.is_empty() {
            return (0.0, 0.0);
        }
        let elapsed = now
            .saturating_duration_since(self.started_at)
            .min(self.window);
        let secs = elapsed.as_secs_f64();
        if secs <= 0.0 {
            return (0.0, 0.0);
        }
        let fps = self.entries.len() as f64 / secs;
        let kbps = (self.total_bytes as f64 * 8.0) / (secs * 1_000.0);
        (fps, kbps)
    }
}

struct QueuedClientPacket {
    packet: EncodedPacket,
    enqueued_at: Instant,
}

struct QueueWaitTracker {
    samples_us: VecDeque<u64>,
    max_samples: usize,
}

impl QueueWaitTracker {
    fn new() -> Self {
        Self {
            samples_us: VecDeque::with_capacity(DEFAULT_MAX_LATENCY_SAMPLES),
            max_samples: DEFAULT_MAX_LATENCY_SAMPLES,
        }
    }

    fn record_us(&mut self, wait_us: u64) {
        if self.samples_us.len() >= self.max_samples {
            self.samples_us.pop_front();
        }
        self.samples_us.push_back(wait_us);
    }

    fn p50_ms(&self) -> Option<f64> {
        if self.samples_us.is_empty() {
            return None;
        }
        let mut sorted: Vec<u64> = self.samples_us.iter().copied().collect();
        sorted.sort_unstable();
        let idx = (sorted.len() - 1) / 2;
        Some(sorted[idx] as f64 / 1_000.0)
    }
}

/// Inter-frame presentation gap threshold in microseconds (`100 ms`) above which a frame gap is
/// counted as a visible presentation stutter.
pub const FRAME_STUTTER_THRESHOLD_US: u64 = 100_000;

/// Lightweight rolling tracker for client inter-frame presentation pacing (P95/P99 intervals and
/// `> 100 ms` stutter counts).
#[derive(Debug, Clone)]
pub struct FramePacingTracker {
    intervals_us: VecDeque<u64>,
    max_samples: usize,
    last_frame_at: Option<Instant>,
    last_source: Option<(u64, u64)>,
    stutter_count_100ms: u64,
    source_pause_count_100ms: u64,
}

impl Default for FramePacingTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl FramePacingTracker {
    /// Creates an empty [`FramePacingTracker`] retaining up to [`DEFAULT_MAX_LATENCY_SAMPLES`]
    /// recent inter-frame intervals.
    #[must_use]
    pub fn new() -> Self {
        Self::with_max_samples(DEFAULT_MAX_LATENCY_SAMPLES)
    }

    /// Creates an empty [`FramePacingTracker`] with a custom rolling window capacity.
    #[must_use]
    pub fn with_max_samples(max_samples: usize) -> Self {
        let cap = max_samples.max(1);
        Self {
            intervals_us: VecDeque::with_capacity(cap),
            max_samples: cap,
            last_frame_at: None,
            last_source: None,
            stutter_count_100ms: 0,
            source_pause_count_100ms: 0,
        }
    }

    /// Records a presented frame timestamp, updating the rolling interval buffer and stutter count
    /// when a previous frame timestamp exists.
    pub fn record_frame(&mut self, presented_at: Instant) {
        self.record_presentation(presented_at, None);
    }

    /// Records a client presentation with a host capture completion timestamp. A long
    /// gap already present at capture can reflect a damage-driven desktop
    /// or a stalled host. Neither case proves that the desktop was idle.
    pub fn record_sourced_frame(
        &mut self,
        presented_at: Instant,
        sequence: u64,
        capture_done_us: u64,
    ) {
        self.record_presentation(presented_at, Some((sequence, capture_done_us)));
    }

    fn record_presentation(&mut self, presented_at: Instant, source: Option<(u64, u64)>) {
        let previous_source = std::mem::replace(&mut self.last_source, source);
        let Some(prev) = self.last_frame_at.replace(presented_at) else {
            return;
        };
        let interval_us = u64::try_from(presented_at.saturating_duration_since(prev).as_micros())
            .unwrap_or(u64::MAX);
        self.record_interval_us(interval_us);

        // Only compare elapsed times within each clock. Keep unexplained
        // gaps, missing sequences, and substantial extra delay as stalls.
        const SOURCE_GAP_TOLERANCE_US: u64 = 25_000;
        if let (Some((prev_seq, prev_us)), Some((seq, us))) = (previous_source, source) {
            let host_gap = us.saturating_sub(prev_us);
            if interval_us > FRAME_STUTTER_THRESHOLD_US
                && host_gap > FRAME_STUTTER_THRESHOLD_US
                && prev_seq.checked_add(1) == Some(seq)
                && host_gap.abs_diff(interval_us) <= SOURCE_GAP_TOLERANCE_US
            {
                self.source_pause_count_100ms = self.source_pause_count_100ms.saturating_add(1);
            }
        }
    }

    /// Records an explicit inter-frame presentation interval in microseconds.
    pub fn record_interval_us(&mut self, interval_us: u64) {
        if interval_us > FRAME_STUTTER_THRESHOLD_US {
            self.stutter_count_100ms = self.stutter_count_100ms.saturating_add(1);
        }
        if self.intervals_us.len() >= self.max_samples {
            self.intervals_us.pop_front();
        }
        self.intervals_us.push_back(interval_us);
    }

    /// Computes `(p95_ms, p99_ms)` over the rolling inter-frame interval buffer in a single sort.
    #[must_use]
    pub fn percentiles_ms(&self) -> (Option<f64>, Option<f64>) {
        if self.intervals_us.is_empty() {
            return (None, None);
        }
        let mut sorted: Vec<u64> = self.intervals_us.iter().copied().collect();
        sorted.sort_unstable();
        let n = sorted.len();
        let idx_for = |pct: f64| -> usize {
            ((pct * n as f64).ceil() as usize)
                .saturating_sub(1)
                .min(n - 1)
        };
        let p95_ms = sorted[idx_for(0.95)] as f64 / 1_000.0;
        let p99_ms = sorted[idx_for(0.99)] as f64 / 1_000.0;
        (Some(p95_ms), Some(p99_ms))
    }

    /// Returns the 95th percentile inter-frame presentation interval in milliseconds, if available.
    #[must_use]
    pub fn p95_ms(&self) -> Option<f64> {
        self.percentiles_ms().0
    }

    /// Returns the 99th percentile inter-frame presentation interval in milliseconds, if available.
    #[must_use]
    pub fn p99_ms(&self) -> Option<f64> {
        self.percentiles_ms().1
    }

    /// Returns the cumulative count of recorded inter-frame intervals exceeding `100 ms`.
    #[must_use]
    pub const fn stutter_count_100ms(&self) -> u64 {
        self.stutter_count_100ms
    }

    /// Subset of the cumulative long gaps also observed at the source.
    #[must_use]
    pub const fn source_pause_count_100ms(&self) -> u64 {
        self.source_pause_count_100ms
    }
}

fn estimate_packet_motion_score(
    is_keyframe: bool,
    payload_len: usize,
    inter_frame_interval: Option<Duration>,
) -> f64 {
    if !is_keyframe
        && payload_len >= CLIENT_CONTENT_MOTION_MIN_PACKET_BYTES
        && inter_frame_interval.is_some_and(|dt| dt <= CLIENT_CONTENT_MOTION_MAX_INTERVAL)
    {
        (payload_len as f64 / 65_536.0).min(1.0)
    } else {
        0.0
    }
}

fn run_client_consumer_worker(
    mut rx: mpsc::Receiver<QueuedClientPacket>,
    mut audio_rx: Option<mpsc::Receiver<AudioDatagram>>,
    mut ctx: ConsumerWorkerContext,
) -> Result<(), M2Error> {
    let mut rendered_count = 0u64;
    let mut last_telemetry_at = Instant::now();
    let mut published_any_telemetry = false;
    let mut rolling_rates = RollingRateWindow::new(ctx.started, ROLLING_RATE_WINDOW);
    let mut queue_wait_tracker = QueueWaitTracker::new();
    let mut frame_pacing = FramePacingTracker::new();
    let mut content_mode_classifier = ContentModeClassifier::default();
    let passthrough_handoff = matches!(
        ctx.decode_stage,
        ClientDecodeStage::EncodedPassthrough { .. }
    );
    let mut run_error: Option<M2Error> = None;

    let mut maybe_publish_telemetry = |sink: &mut dyn FrameSink,
                                       rendered: u64,
                                       rates: &mut RollingRateWindow,
                                       queue_wait: &QueueWaitTracker,
                                       pacing: &FramePacingTracker,
                                       content_mode: ContentMode|
     -> Result<(), M2Error> {
        if !published_any_telemetry
            || rendered.is_multiple_of(TELEMETRY_FRAME_INTERVAL)
            || last_telemetry_at.elapsed() >= TELEMETRY_TIME_INTERVAL
        {
            let now = Instant::now();
            let elapsed_us = u64::try_from(ctx.started.elapsed().as_micros()).unwrap_or(u64::MAX);
            let summary = lock_metrics(&ctx.metrics).summarize(elapsed_us);
            let (live_fps, live_bitrate_kbps) = rates.rates(now);
            let mut telemetry = build_viewer_telemetry(
                &ctx.video_params,
                ctx.codec,
                ctx.decoder_backend,
                &ctx.network_path,
                &summary,
                "Streaming",
                (
                    ctx.input_enabled,
                    ctx.input_events_sent
                        .as_ref()
                        .map(|counter| counter.load(Ordering::Relaxed)),
                ),
                queue_wait.p50_ms(),
                passthrough_handoff,
                pacing,
                content_mode,
                (
                    ctx.nack_requests_sent.load(Ordering::Relaxed),
                    ctx.nack_recovered_frames.load(Ordering::Relaxed),
                    ctx.fec_recovered_frames.load(Ordering::Relaxed),
                ),
            );
            telemetry.fps = live_fps;
            telemetry.bitrate_kbps = live_bitrate_kbps;
            sink.publish_telemetry(&telemetry)?;
            published_any_telemetry = true;
            last_telemetry_at = now;
        }
        Ok(())
    };

    enum NextConsumerItem {
        Video(QueuedClientPacket),
        Audio(AudioDatagram),
        DrainDecoder,
        VideoClosed,
        AudioClosed,
    }

    let rt_handle = tokio::runtime::Handle::current();
    let mut pending_async_bytes = 0u64;
    let mut pending_async_keyframe = false;

    loop {
        if ctx.cancel.load(Ordering::Acquire) {
            break;
        }
        if ctx.max_frames > 0 && rendered_count >= ctx.max_frames {
            ctx.hit_limit.store(true, Ordering::Release);
            break;
        }

        let has_pending_decode = matches!(
            &ctx.decode_stage,
            ClientDecodeStage::Decode(decoder) if decoder.has_pending_frames()
        );

        let next_item = if audio_rx.is_none() && !has_pending_decode {
            match rx.blocking_recv() {
                Some(queued) => NextConsumerItem::Video(queued),
                None => NextConsumerItem::VideoClosed,
            }
        } else {
            rt_handle.block_on(async {
                tokio::select! {
                    maybe_audio = async {
                        match audio_rx.as_mut() {
                            Some(arx) => arx.recv().await,
                            None => std::future::pending().await,
                        }
                    }, if audio_rx.is_some() => {
                        match maybe_audio {
                            Some(audio) => NextConsumerItem::Audio(audio),
                            None => NextConsumerItem::AudioClosed,
                        }
                    }
                    maybe_video = rx.recv() => {
                        match maybe_video {
                            Some(queued) => NextConsumerItem::Video(queued),
                            None => NextConsumerItem::VideoClosed,
                        }
                    }
                    () = tokio::time::sleep(CLIENT_DECODER_DRAIN_POLL), if has_pending_decode => {
                        NextConsumerItem::DrainDecoder
                    }
                }
            })
        };

        if ctx.cancel.load(Ordering::Acquire) {
            break;
        }

        let next_queued = match next_item {
            NextConsumerItem::Video(queued) => Some(queued),
            NextConsumerItem::DrainDecoder => None,
            NextConsumerItem::VideoClosed => break,
            NextConsumerItem::AudioClosed => {
                audio_rx = None;
                continue;
            }
            NextConsumerItem::Audio(audio) => {
                if let Err(err) = ctx.sink.present_audio(&audio) {
                    run_error = Some(err);
                    break;
                }
                continue;
            }
        };

        let mut decoded_batch: Option<(Vec<DecodedFrame>, u64, bool)> = None;

        match next_queued {
            None => {
                if let ClientDecodeStage::Decode(decoder) = &mut ctx.decode_stage {
                    match decoder.try_recv_decoded() {
                        Ok(decoded_frames) if !decoded_frames.is_empty() => {
                            let bytes = std::mem::take(&mut pending_async_bytes);
                            let is_kf = std::mem::take(&mut pending_async_keyframe);
                            decoded_batch = Some((decoded_frames, bytes, is_kf));
                        }
                        Ok(_) => {}
                        Err(err) => {
                            run_error = Some(M2Error::Media(err));
                        }
                    }
                }
            }
            Some(queued) => {
                let queue_wait_us =
                    u64::try_from(queued.enqueued_at.elapsed().as_micros()).unwrap_or(u64::MAX);
                queue_wait_tracker.record_us(queue_wait_us);
                let mut packet = queued.packet;
                packet.codec = ctx.codec;

                match &mut ctx.decode_stage {
                    ClientDecodeStage::Decode(decoder) => match decoder.decode(&packet) {
                        Ok(decoded_frames) => {
                            if decoded_frames.is_empty() {
                                pending_async_bytes =
                                    pending_async_bytes.saturating_add(packet.payload.len() as u64);
                                pending_async_keyframe |= packet.is_keyframe;
                            } else {
                                let bytes = std::mem::take(&mut pending_async_bytes)
                                    .saturating_add(packet.payload.len() as u64);
                                let is_kf = std::mem::take(&mut pending_async_keyframe)
                                    || packet.is_keyframe;
                                decoded_batch = Some((decoded_frames, bytes, is_kf));
                            }
                        }
                        Err(err) => {
                            run_error = Some(M2Error::Media(err));
                        }
                    },
                    ClientDecodeStage::EncodedPassthrough {
                        backend,
                        dimensions,
                    } => match ctx.sink.present_encoded(&packet, *dimensions) {
                        Ok(present_dur) => {
                            let render_us =
                                u64::try_from(present_dur.as_micros()).unwrap_or(u64::MAX);
                            let meta = DecodedFrame {
                                sequence: packet.sequence,
                                dimensions: *dimensions,
                                pixel_format: PixelFormat::Bgra8,
                                backend: *backend,
                                is_keyframe: packet.is_keyframe,
                                capture_start_us: packet.capture_start_us,
                                capture_done_us: packet.capture_done_us,
                                encode_start_us: packet.encode_start_us,
                                encode_done_us: packet.encode_done_us,
                                decode_start_us: 0,
                                decode_done_us: 0,
                                data: Vec::new(),
                            };
                            {
                                let mut guard = lock_metrics(&ctx.metrics);
                                guard.record_frame_decoded(&meta);
                                guard.record_frame_rendered(render_us);
                            }
                            let presented_at = Instant::now();
                            let inter_frame_interval = frame_pacing
                                .last_frame_at
                                .map(|prev| presented_at.saturating_duration_since(prev));
                            content_mode_classifier.observe(estimate_packet_motion_score(
                                packet.is_keyframe,
                                packet.payload.len(),
                                inter_frame_interval,
                            ));
                            rolling_rates.record(presented_at, packet.payload.len() as u64);
                            frame_pacing.record_sourced_frame(
                                presented_at,
                                packet.sequence,
                                packet.capture_done_us,
                            );
                            rendered_count = rendered_count.saturating_add(1);
                            if let Err(err) = maybe_publish_telemetry(
                                &mut *ctx.sink,
                                rendered_count,
                                &mut rolling_rates,
                                &queue_wait_tracker,
                                &frame_pacing,
                                content_mode_classifier.current_mode(),
                            ) {
                                run_error = Some(err);
                            }
                        }
                        Err(err) => {
                            run_error = Some(err);
                        }
                    },
                }
            }
        }

        if let Some((decoded_frames, mut packet_bytes, is_keyframe)) = decoded_batch {
            for decoded in decoded_frames {
                if ctx.max_frames > 0 && rendered_count >= ctx.max_frames {
                    break;
                }
                let render_dur = match ctx.sink.present(&decoded) {
                    Ok(dur) => dur,
                    Err(err) => {
                        run_error = Some(err);
                        break;
                    }
                };
                let render_us = u64::try_from(render_dur.as_micros()).unwrap_or(u64::MAX);
                {
                    let mut guard = lock_metrics(&ctx.metrics);
                    guard.record_frame_decoded(&decoded);
                    guard.record_frame_rendered(render_us);
                }
                let presented_at = Instant::now();
                let inter_frame_interval = frame_pacing
                    .last_frame_at
                    .map(|prev| presented_at.saturating_duration_since(prev));
                content_mode_classifier.observe(estimate_packet_motion_score(
                    is_keyframe,
                    usize::try_from(packet_bytes).unwrap_or(usize::MAX),
                    inter_frame_interval,
                ));
                rolling_rates.record(presented_at, packet_bytes);
                frame_pacing.record_sourced_frame(
                    presented_at,
                    decoded.sequence,
                    decoded.capture_done_us,
                );
                packet_bytes = 0;
                rendered_count = rendered_count.saturating_add(1);
                if let Err(err) = maybe_publish_telemetry(
                    &mut *ctx.sink,
                    rendered_count,
                    &mut rolling_rates,
                    &queue_wait_tracker,
                    &frame_pacing,
                    content_mode_classifier.current_mode(),
                ) {
                    run_error = Some(err);
                    break;
                }
            }
        }

        if run_error.is_some() {
            break;
        }
        if ctx.max_frames > 0 && rendered_count >= ctx.max_frames {
            ctx.hit_limit.store(true, Ordering::Release);
            break;
        }
    }

    // Close the receiver before flush/finish so the async QUIC task wakes immediately if still active.
    drop(rx);
    if run_error.is_some() || ctx.hit_limit.load(Ordering::Acquire) {
        ctx.done.notify_one();
    }

    if run_error.is_none()
        && !ctx.cancel.load(Ordering::Acquire)
        && (ctx.max_frames == 0 || rendered_count < ctx.max_frames)
    {
        if let ClientDecodeStage::Decode(decoder) = &mut ctx.decode_stage {
            match decoder.flush() {
                Ok(trailing) => {
                    for decoded in trailing {
                        if ctx.max_frames > 0 && rendered_count >= ctx.max_frames {
                            break;
                        }
                        let render_dur = match ctx.sink.present(&decoded) {
                            Ok(dur) => dur,
                            Err(err) => {
                                run_error = Some(err);
                                break;
                            }
                        };
                        let render_us = u64::try_from(render_dur.as_micros()).unwrap_or(u64::MAX);
                        {
                            let mut guard = lock_metrics(&ctx.metrics);
                            guard.record_frame_decoded(&decoded);
                            guard.record_frame_rendered(render_us);
                        }
                        frame_pacing.record_sourced_frame(
                            Instant::now(),
                            decoded.sequence,
                            decoded.capture_done_us,
                        );
                        rendered_count = rendered_count.saturating_add(1);
                    }
                }
                Err(err) => {
                    run_error = Some(M2Error::Media(err));
                }
            }
        }
    }

    if run_error.is_none() {
        let elapsed_us = u64::try_from(ctx.started.elapsed().as_micros()).unwrap_or(u64::MAX);
        let summary = lock_metrics(&ctx.metrics).summarize(elapsed_us);
        let final_status = {
            let reason_opt = ctx
                .end_reason
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            match reason_opt {
                Some(reason) if !is_expected_session_end_reason(&reason) => {
                    format!("Stream ended ({reason})")
                }
                _ => "Stream ended".to_string(),
            }
        };
        let final_telemetry = build_viewer_telemetry(
            &ctx.video_params,
            ctx.codec,
            ctx.decoder_backend,
            &ctx.network_path,
            &summary,
            &final_status,
            (
                ctx.input_enabled,
                ctx.input_events_sent
                    .as_ref()
                    .map(|counter| counter.load(Ordering::Relaxed)),
            ),
            queue_wait_tracker.p50_ms(),
            passthrough_handoff,
            &frame_pacing,
            content_mode_classifier.current_mode(),
            (
                ctx.nack_requests_sent.load(Ordering::Relaxed),
                ctx.nack_recovered_frames.load(Ordering::Relaxed),
                ctx.fec_recovered_frames.load(Ordering::Relaxed),
            ),
        );
        let _ = ctx.sink.publish_telemetry(&final_telemetry);
    }

    let finish_res = ctx.sink.finish();
    ctx.done.notify_one();

    if let Some(err) = run_error {
        return Err(err);
    }
    finish_res
}

async fn run_client_stream_inner(
    mut session: ClientVideoSession,
    decode_stage: ClientDecodeStage,
    sink: Box<dyn FrameSink>,
    options: ClientStreamOptions<'_>,
) -> Result<M2SessionReport, M2Error> {
    let ClientStreamOptions {
        mode,
        max_frames,
        mut warnings,
        mut shutdown,
        mut input_bridge,
        override_codec,
        override_video_params,
    } = options;
    let protocol_version = session.negotiated().version.to_string();
    let codec = override_codec.unwrap_or(session.negotiated().codec);
    let video_params = override_video_params.unwrap_or_else(|| session.video_params().clone());
    let remote_addr = session.remote_addr();
    let decoder_backend = decode_stage.backend();
    let decoder_hardware_accelerated = decode_stage.is_hardware();
    let render_sink = sink.name().to_string();
    let input_enabled = input_bridge.as_ref().map(|_| true);
    let input_events_sent = input_bridge
        .as_ref()
        .map(ClientInputBridge::events_sent_counter);

    // Sample control-stream RTT and probe Tailscale peer path concurrently up front so loopback
    // stays zero-overhead and Tailscale peers resolve direct vs relayed without blocking streaming.
    let (rtt_probe, network_path) = tokio::join!(
        tokio::time::timeout(Duration::from_millis(500), session.ping_rtt(1)),
        detect_network_path_label(remote_addr),
    );

    let started = Instant::now();
    let metrics = Arc::new(Mutex::new(ClientVideoMetricsCollector::new()));

    if let Ok(Ok(rtt_dur)) = rtt_probe {
        let rtt_us = u64::try_from(rtt_dur.as_micros())
            .unwrap_or(u64::MAX)
            .max(1);
        lock_metrics(&metrics).record_rtt_us(rtt_us);
    } else {
        let rtt_us = u64::try_from(session.rtt().as_micros()).unwrap_or(u64::MAX);
        if rtt_us > 0 {
            lock_metrics(&metrics).record_rtt_us(rtt_us);
        }
    }

    let drop_when_full = mode != "loopback-bench";
    let consumer_capacity = if drop_when_full {
        CLIENT_LIVE_CONSUMER_CHANNEL_CAPACITY
    } else {
        CLIENT_CONSUMER_CHANNEL_CAPACITY
    };
    let (tx, rx) = mpsc::channel::<QueuedClientPacket>(consumer_capacity);
    let audio_rx = if session.app_audio_enabled() {
        let (audio_tx, audio_rx) = mpsc::channel::<AudioDatagram>(64);
        session.set_audio_sender(audio_tx);
        Some(audio_rx)
    } else {
        None
    };
    let cancel_consumer = Arc::new(AtomicBool::new(false));
    let consumer_hit_limit = Arc::new(AtomicBool::new(false));
    let consumer_done = Arc::new(Notify::new());
    let nack_requests_sent = Arc::new(AtomicU64::new(0));
    let nack_recovered_frames = Arc::new(AtomicU64::new(0));
    let fec_recovered_frames = Arc::new(AtomicU64::new(0));
    let end_reason = Arc::new(Mutex::new(None::<String>));

    let worker_ctx = ConsumerWorkerContext {
        decode_stage,
        sink,
        video_params: video_params.clone(),
        codec,
        decoder_backend,
        network_path: network_path.clone(),
        started,
        max_frames,
        metrics: Arc::clone(&metrics),
        cancel: Arc::clone(&cancel_consumer),
        hit_limit: Arc::clone(&consumer_hit_limit),
        done: Arc::clone(&consumer_done),
        input_enabled,
        input_events_sent,
        nack_requests_sent: Arc::clone(&nack_requests_sent),
        nack_recovered_frames: Arc::clone(&nack_recovered_frames),
        fec_recovered_frames: Arc::clone(&fec_recovered_frames),
        end_reason: Arc::clone(&end_reason),
    };
    let worker =
        tokio::task::spawn_blocking(move || run_client_consumer_worker(rx, audio_rx, worker_ctx));

    let mut first_packet_at = None;
    let mut last_forwarded_seq: Option<u64> = None;
    let mut recv_error: Option<M2Error> = None;
    let mut resize_rx = input_bridge
        .as_mut()
        .and_then(|bridge| bridge.resize_rx.take());
    let mut close_rx = input_bridge
        .as_mut()
        .and_then(|bridge| bridge.close_rx.take());

    if max_frames == 0 && mode != "loopback-bench" {
        session.set_initial_sync_retry_interval(Some(CLIENT_INITIAL_SYNC_RETRY_INTERVAL));
    }

    loop {
        // Send between complete frames so dragging never cancels a partial QUIC read.
        let resize = resize_rx
            .as_mut()
            .filter(|rx| rx.has_changed().unwrap_or(false))
            .and_then(|rx| *rx.borrow_and_update());
        if let Some((w, h)) = resize {
            if let Err(err) = session
                .send_apps_envelope(vec![crate::apps_cli::resize_request(w, h)])
                .await
            {
                recv_error = Some(err.into());
                break;
            }
        }
        tokio::select! {
            event_res = session.recv_next_frame() => {
                match event_res {
                    Ok(ClientRecvEvent::Frame {
                        frame,
                        datagrams_received,
                        bytes_received,
                        dropped,
                        keyframe_requested,
                    }) => {
                        nack_requests_sent.store(session.nack_requests_sent(), Ordering::Relaxed);
                        nack_recovered_frames
                            .store(session.nack_recovered_frames(), Ordering::Relaxed);
                        fec_recovered_frames
                            .store(session.fec_recovered_frames(), Ordering::Relaxed);
                        {
                            let mut guard = lock_metrics(&metrics);
                            if datagrams_received > 0 {
                                guard.record_datagram(bytes_received);
                                for _ in 1..datagrams_received {
                                    guard.record_datagram(0);
                                }
                            }
                            for (_seq, reason) in dropped {
                                match reason {
                                    DropReason::IncompleteFrame => {
                                        guard.record_frame_dropped(FrameDropKind::NetworkIncomplete);
                                    }
                                    DropReason::AwaitingKeyframe | DropReason::StaleGopJump => {
                                        guard.record_frame_dropped(FrameDropKind::DependencySkip);
                                    }
                                    DropReason::DuplicateOrLate => {}
                                }
                            }
                            if keyframe_requested {
                                guard.record_keyframe_request();
                            }
                            guard.record_frame_received();

                            let rtt_us =
                                u64::try_from(session.rtt().as_micros()).unwrap_or(u64::MAX);
                            if rtt_us > 0 {
                                guard.record_rtt_us(rtt_us);
                            }
                        }

                        let packet = frame.into_encoded_packet(codec, video_params.encoder_backend);
                        if drop_when_full {
                            let opening = first_packet_at.get_or_insert_with(Instant::now);
                            let pkt_seq = packet.sequence;
                            let pkt_is_keyframe = packet.is_keyframe;
                            if session.awaiting_consumer_keyframe() && !pkt_is_keyframe {
                                lock_metrics(&metrics)
                                    .record_frame_dropped(FrameDropKind::DependencySkip);
                            } else {
                                let queued = QueuedClientPacket {
                                    packet,
                                    enqueued_at: Instant::now(),
                                };
                                match tx.try_send(queued) {
                                    Ok(()) => {
                                        session.consumer_keyframe_queued();
                                        last_forwarded_seq = Some(pkt_seq);
                                    }
                                    Err(mpsc::error::TrySendError::Full(queued)) => {
                                        if consumer_hit_limit.load(Ordering::Acquire) {
                                            let _ =
                                                session.send_session_end("max frames reached").await;
                                            break;
                                        }
                                        let timeout = if pkt_is_keyframe {
                                            CLIENT_KEYFRAME_SEND_TIMEOUT
                                        } else {
                                            CLIENT_DELTA_SEND_TIMEOUT
                                        };
                                        let startup_remaining = CLIENT_CONSUMER_STARTUP_BUDGET
                                            .saturating_sub(opening.elapsed());
                                        match tx.send_timeout(queued, timeout.max(startup_remaining)).await {
                                            Ok(()) => {
                                                session.consumer_keyframe_queued();
                                                last_forwarded_seq = Some(pkt_seq);
                                            }
                                            Err(mpsc::error::SendTimeoutError::Closed(_)) => {
                                                if consumer_hit_limit.load(Ordering::Acquire) {
                                                    let _ = session.send_session_end("max frames reached").await;
                                                }
                                                break;
                                            }
                                            Err(mpsc::error::SendTimeoutError::Timeout(_)) => {
                                                {
                                                    let mut guard = lock_metrics(&metrics);
                                                    guard.record_frame_dropped(FrameDropKind::RenderSkip);
                                                    guard.record_keyframe_request();
                                                }
                                                if let Err(err) = session.request_consumer_keyframe(last_forwarded_seq).await {
                                                    recv_error = Some(err.into());
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                    Err(mpsc::error::TrySendError::Closed(_)) => {
                                        if consumer_hit_limit.load(Ordering::Acquire) {
                                            let _ =
                                                session.send_session_end("max frames reached").await;
                                        }
                                        break;
                                    }
                                }
                            }
                        } else if tx
                            .send(QueuedClientPacket {
                                packet,
                                enqueued_at: Instant::now(),
                            })
                            .await
                            .is_err()
                        {
                            if consumer_hit_limit.load(Ordering::Acquire) {
                                let _ = session.send_session_end("max frames reached").await;
                            }
                            break;
                        }
                    }
                    Ok(ClientRecvEvent::Ended { reason }) => {
                        let clean = sanitize_text(&reason);
                        *end_reason
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            Some(clean.clone());
                        if !is_expected_session_end_reason(&clean) {
                            eprintln!("Client session ended: {clean}");
                            push_runtime_warning(
                                &mut warnings,
                                &format!("Session ended: {clean}"),
                            );
                        }
                        break;
                    }
                    Err(err) => {
                        recv_error = Some(M2Error::Transport(err));
                        break;
                    }
                }
            }
            () = consumer_done.notified() => {
                if consumer_hit_limit.load(Ordering::Acquire) {
                    let _ = session.send_session_end("max frames reached").await;
                }
                break;
            }
            changed = async {
                match close_rx.as_mut() {
                    Some(rx) => rx.changed().await,
                    None => std::future::pending().await,
                }
            }, if close_rx.is_some() => {
                if changed.is_ok()
                    && close_rx
                        .as_mut()
                        .is_some_and(|rx| *rx.borrow_and_update())
                {
                    cancel_consumer.store(true, Ordering::Release);
                    break;
                }
                close_rx = None;
            }
            () = wait_for_shutdown(&mut shutdown) => {
                cancel_consumer.store(true, Ordering::Release);
                let _ = session.send_session_cancel("client cancelled").await;
                break;
            }
        }
    }

    nack_requests_sent.store(session.nack_requests_sent(), Ordering::Relaxed);
    nack_recovered_frames.store(session.nack_recovered_frames(), Ordering::Relaxed);
    fec_recovered_frames.store(session.fec_recovered_frames(), Ordering::Relaxed);

    drop(tx);
    session.clear_audio_sender();
    let worker_res = worker
        .await
        .map_err(|err| M2Error::Sink(format!("client render worker panicked: {err}")))?;
    let host_ended = end_reason
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_some();
    let app_close_requested = if let Some(ref bridge) = input_bridge {
        if recv_error.is_none() && !consumer_hit_limit.load(Ordering::Acquire) && !host_ended {
            bridge
                .wait_for_close_drain(Duration::from_millis(250))
                .await
        } else {
            false
        }
    } else {
        false
    };
    if app_close_requested {
        let _ = session
            .send_apps_envelope(vec![crate::apps_cli::close_app_request()])
            .await;
        let _ = session.send_session_end("app window closed").await;
        let _ =
            tokio::time::timeout(Duration::from_millis(250), session.connection().closed()).await;
    }
    if let Some(ref bridge) = input_bridge {
        bridge.signal_stop();
    }
    if let Some(bridge) = input_bridge {
        warnings.extend(bridge.stop().await);
    }
    session.close();

    if let Some(err) = recv_error {
        return Err(err);
    }
    match worker_res {
        Ok(()) => {}
        Err(M2Error::Io(ref err))
            if app_close_requested && err.kind() == std::io::ErrorKind::BrokenPipe => {}
        Err(err) => return Err(err),
    }

    let elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    let summary = lock_metrics(&metrics).summarize(elapsed_us);

    Ok(M2SessionReport {
        schema_version: SCHEMA_VERSION,
        mode: mode.to_string(),
        platform: current_platform_id(),
        protocol_version,
        codec: codec.as_str().to_string(),
        encoder_backend: video_params.encoder_backend.as_str().to_string(),
        encoder_hardware_accelerated: video_params.hardware_accelerated,
        decoder_backend: decoder_backend.as_str().to_string(),
        decoder_hardware_accelerated,
        width: video_params.width,
        height: video_params.height,
        target_fps: video_params.fps,
        network_path,
        render_sink,
        metrics: summary,
        warnings,
    })
}

#[allow(clippy::too_many_arguments)] // -- internal telemetry snapshot builder grouping negotiated params and live counters
fn build_viewer_telemetry(
    video: &VideoStreamParams,
    codec: Codec,
    decoder_backend: DecoderBackendKind,
    network_path: &str,
    summary: &ClientVideoMetricsSummary,
    status_text: &str,
    input_meta: (Option<bool>, Option<u64>),
    queue_wait_p50_ms: Option<f64>,
    passthrough_handoff: bool,
    pacing: &FramePacingTracker,
    content_mode: ContentMode,
    recovery_stats: (u64, u64, u64),
) -> ViewerTelemetry {
    let (input_enabled, input_events_sent) = input_meta;
    let (frame_interval_p95_ms, frame_interval_p99_ms) = pacing.percentiles_ms();
    let (nack_requests_sent, nack_recovered_frames, fec_recovered_frames) = recovery_stats;
    ViewerTelemetry {
        width: video.width,
        height: video.height,
        fps: summary.achieved_fps,
        codec: codec.as_str().to_string(),
        decoder_backend: decoder_backend.as_str().to_string(),
        hardware_accelerated: decoder_backend.is_hardware(),
        bitrate_kbps: summary.avg_bitrate_kbps,
        network_path: network_path.to_string(),
        rtt_ms: summary.rtt_ms.p50_ms,
        dropped_frames: summary.frames_dropped_total,
        capture_p50_ms: summary.capture_ms.p50_ms,
        encode_p50_ms: summary.encode_ms.p50_ms,
        decode_p50_ms: summary.decode_ms.p50_ms,
        render_p50_ms: summary.render_ms.p50_ms,
        status_text: status_text.to_string(),
        input_enabled,
        input_events_sent,
        click_to_display_p50_ms: None,
        encoder_backend: Some(video.encoder_backend.as_str().to_string()),
        encoder_hardware_accelerated: Some(video.hardware_accelerated),
        queue_wait_p50_ms,
        network_dropped_frames: Some(summary.frames_dropped_network),
        render_skipped_frames: Some(summary.frames_dropped_render),
        keyframe_requests: Some(summary.keyframe_requests_sent),
        quality_mode: Some(QualityProfile::Auto.as_str().to_string()),
        passthrough_handoff: Some(passthrough_handoff),
        dependency_dropped_frames: Some(summary.frames_dropped_dependency),
        frame_interval_p95_ms,
        frame_interval_p99_ms,
        stutter_count_100ms: Some(pacing.stutter_count_100ms()),
        source_pause_count_100ms: Some(pacing.source_pause_count_100ms()),
        content_mode: Some(content_mode.as_str().to_string()),
        nack_requests_sent: Some(nack_requests_sent),
        nack_recovered_frames: Some(nack_recovered_frames),
        fec_recovered_frames: Some(fec_recovered_frames),
    }
}

/// Runs an in-process end-to-end QUIC loopback benchmark (`SyntheticFrameSource` -> encoder ->
/// `QuicVideoServer` -> `ClientVideoSession` -> decoder -> `HeadlessBenchSink`).
///
/// # Errors
///
/// Returns [`M2Error`] if capture, encoder/decoder setup, QUIC handshake, or streaming fails.
pub async fn run_loopback_bench(config: &LoopbackBenchConfig) -> Result<M2SessionReport, M2Error> {
    let dimensions = VideoDimensions::new(config.width, config.height)?;
    // Use NV12 (1.5 bytes/pixel) on even dimensions to cut raw pixel bandwidth by 2.67x on
    // large ultrawide frames (e.g. 5120x1440: 11.06 MiB NV12 vs 29.49 MiB BGRA) and avoid
    // BGRA -> NV12 colorspace conversion inside hardware encoders/decoders.
    let capture_format = preferred_wayland_capture_format(config.width, config.height);
    let source = SyntheticFrameSource::new(SyntheticSourceConfig {
        width: config.width,
        height: config.height,
        fps: config.fps,
        pixel_format: capture_format,
        max_frames: Some(config.frames),
        pace_realtime: config.pace_realtime,
    })?;

    let input_format = convert_pixel_format(source.source_info().pixel_format);
    let enc_config = EncoderConfig {
        dimensions,
        fps: config.fps,
        bitrate_kbps: config.bitrate_kbps,
        keyframe_interval: host_keyframe_interval(config.fps),
        input_format,
        vaapi_device: None,
    };
    let BuiltEncoder {
        encoder,
        negotiated: negotiated_encoder,
        warnings: host_warnings,
    } = build_encoder(config.encoder, enc_config)?;

    let video_params = VideoStreamParams {
        width: config.width,
        height: config.height,
        fps: config.fps,
        encoder_backend: negotiated_encoder.backend,
        hardware_accelerated: negotiated_encoder.backend.is_hardware(),
    };
    let offer = negotiation_offer_for_codec(true, true, negotiated_encoder.codec);

    let server = QuicVideoServer::bind(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        HostStreamConfig {
            offer: offer.clone(),
            video: video_params.clone(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )?;
    let server_addr = server.local_addr()?;
    let fingerprint = server.fingerprint();

    let (host_session, client_session) = tokio::try_join!(
        server.accept_session(),
        ClientVideoSession::connect(
            server_addr,
            ClientConnectConfig {
                offer,
                preferred_width: config.width,
                preferred_height: config.height,
                preferred_fps: config.fps,
                network_policy: NetworkPolicy::TailscaleOrLoopback,
                trust_policy: TrustPolicy::PinnedFingerprint(fingerprint),
                reassembler: FrameReassemblerConfig::default(),
            }
        )
    )?;

    let decoder_dims = VideoDimensions::new(
        client_session.video_params().width,
        client_session.video_params().height,
    )?;
    let decoder = build_decoder_with_format(config.decoder, decoder_dims, input_format)?;
    let sink = Box::new(HeadlessBenchSink::new());

    let (host_report, mut client_report) = tokio::try_join!(
        run_host_stream(
            host_session,
            Box::new(source),
            encoder,
            video_params,
            config.frames,
            host_warnings,
            None,
        ),
        run_client_stream(
            client_session,
            decoder,
            sink,
            "loopback-bench",
            0,
            Vec::new(),
            None,
        )
    )?;

    server.close();

    if !host_report.warnings.is_empty() {
        let mut combined = host_report.warnings;
        combined.extend(client_report.warnings);
        client_report.warnings = combined;
    }

    Ok(client_report)
}

fn build_host_input_injector(
    config: &HostCliConfig,
    resolved_width: u32,
    resolved_height: u32,
    captured_macos_display_id: Option<u32>,
    app_window: Option<MacOsAppWindowTarget>,
) -> Result<(Box<dyn InputInjector>, Vec<String>), M2Error> {
    let mut warnings = Vec::new();
    let platform = Platform::current();
    let backend_preference = match config.input_backend {
        InputBackendChoice::Auto => WaylandInputBackendPreference::Auto,
        InputBackendChoice::Mutter => WaylandInputBackendPreference::MutterDirect,
        InputBackendChoice::Portal => WaylandInputBackendPreference::XdgPortal,
    };

    let build_wayland_cfg = || -> WaylandInputConfig {
        let mut cfg = WaylandInputConfig::new(resolved_width, resolved_height);
        cfg.backend_preference = backend_preference;
        cfg.profile = format!("{}-input", config.profile);
        cfg.allow_interactive = !config.unattended;
        cfg
    };

    if let Some(win) = app_window {
        if !matches!(
            config.input,
            InputInjectorChoice::None | InputInjectorChoice::Fake
        ) {
            let bounds = CgDisplayBounds::new(win.x, win.y, win.width, win.height)?;
            let window_mode = match config.app_input_mode {
                AppInputModeChoice::Background => MacOsWindowInputMode::Background,
                AppInputModeChoice::Foreground => MacOsWindowInputMode::Foreground,
            };
            let injector = MacOsCgEventInjector::connect_window_with_mode(
                win.window_id,
                win.owner_pid,
                bounds,
                window_mode,
            )?;
            return Ok((Box::new(injector), warnings));
        }
    }
    let build_macos_input_cfg = || MacOsInputConfig {
        display_id: captured_macos_display_id.or(config.display_id),
        bounds_override: None,
    };

    match config.input {
        InputInjectorChoice::None => Ok((Box::new(NoopInputInjector::new()), warnings)),
        InputInjectorChoice::Fake => Ok((Box::new(FakeInputInjector::new()), warnings)),
        InputInjectorChoice::Wayland => {
            let injector = WaylandRemoteDesktopInjector::connect(build_wayland_cfg())?;
            if let Some(warning) = injector.touchpad_warning() {
                warnings.push(sanitize_text(warning));
            }
            Ok((Box::new(injector), warnings))
        }
        InputInjectorChoice::MacOs => {
            let injector = MacOsCgEventInjector::connect(build_macos_input_cfg())?;
            Ok((Box::new(injector), warnings))
        }
        InputInjectorChoice::Auto => {
            if platform == Platform::MacOs {
                if matches!(config.source, HostSourceChoice::Synthetic) {
                    warnings.push(
                        "Synthetic capture source selected on macOS; using fake input injector (pass `--input macos` to force live CoreGraphics CGEvent injection)."
                            .to_string(),
                    );
                    Ok((Box::new(FakeInputInjector::new()), warnings))
                } else {
                    match MacOsCgEventInjector::connect(build_macos_input_cfg()) {
                        Ok(injector) => Ok((Box::new(injector), warnings)),
                        Err(err) => {
                            warnings.push(sanitize_text(&format!(
                                "macOS CoreGraphics CGEvent input injection unavailable ({err}); selected fake input injector."
                            )));
                            Ok((Box::new(FakeInputInjector::new()), warnings))
                        }
                    }
                }
            } else if platform != Platform::Linux {
                warnings.push(format!(
                    "Live input injection is unavailable on `{}`; selected fake input injector.",
                    platform.as_str()
                ));
                Ok((Box::new(FakeInputInjector::new()), warnings))
            } else {
                match WaylandRemoteDesktopInjector::connect(build_wayland_cfg()) {
                    Ok(injector) => {
                        if let Some(warning) = injector.touchpad_warning() {
                            warnings.push(sanitize_text(warning));
                        }
                        Ok((Box::new(injector), warnings))
                    }
                    Err(err) => {
                        warnings.push(sanitize_text(&format!(
                            "Wayland RemoteDesktop input injection unavailable ({err}); selected fake input injector."
                        )));
                        Ok((Box::new(FakeInputInjector::new()), warnings))
                    }
                }
            }
        }
    }
}

const fn direct_encoder_backend_kind(kind: DirectEncoderKind) -> EncoderBackendKind {
    match kind {
        DirectEncoderKind::NvencCuda | DirectEncoderKind::Nvenc => EncoderBackendKind::Nvenc,
        DirectEncoderKind::VaApi => EncoderBackendKind::VaApi,
        DirectEncoderKind::VideoToolbox => EncoderBackendKind::VideoToolbox,
        DirectEncoderKind::X264 => EncoderBackendKind::SoftwareX264,
    }
}

/// Resolves the `--codec` request passed to `QuickmoteMacCapture --encode` and the initial
/// expected [`Codec`] used for bitrate estimation before `READY_ENCODED` reports the active codec.
///
/// - Dimensions exceeding `4096 px` require `Some(DirectVideoCodec::Hevc)`.
/// - When `prefer_hevc` is `true` and dimensions are `<= 4096 px`, passes `None` (`--codec auto`)
///   so older Macs without hardware HEVC encode cleanly fall back to H.264 in Swift.
/// - When `prefer_hevc` is `false` and dimensions are `<= 4096 px`, requests
///   `Some(DirectVideoCodec::H264)`.
const fn select_macos_encoded_codec_request(
    prefer_hevc: bool,
    req_width: u32,
    req_height: u32,
) -> (Option<DirectVideoCodec>, Codec) {
    if req_width > 4096 || req_height > 4096 {
        (Some(DirectVideoCodec::Hevc), Codec::Hevc)
    } else if prefer_hevc {
        (None, Codec::Hevc)
    } else {
        (Some(DirectVideoCodec::H264), Codec::H264)
    }
}

fn try_connect_direct_wayland_encoded(
    config: &HostCliConfig,
    max_frames: Option<u64>,
) -> Option<Result<WaylandEncodedH264Source, CaptureError>> {
    if Platform::current() != Platform::Linux {
        return None;
    }
    if matches!(config.source, HostSourceChoice::Synthetic) {
        return None;
    }
    let encoder_preference = match config.encoder {
        EncoderChoice::Auto => DirectEncoderPreference::Auto,
        EncoderChoice::Nvenc => DirectEncoderPreference::Nvenc,
        EncoderChoice::VaApi => DirectEncoderPreference::VaApi,
        EncoderChoice::X264 => DirectEncoderPreference::X264,
        EncoderChoice::VideoToolbox | EncoderChoice::Fake => return None,
    };
    let token_store_dir = match default_restore_token_dir() {
        Ok(dir) => dir,
        Err(err) => return Some(Err(err)),
    };
    let source_types = match config.portal_source {
        PortalSourceChoice::Monitor => vec![PortalSourceType::Monitor],
        PortalSourceChoice::Virtual => vec![PortalSourceType::Virtual],
    };
    let backend_preference = match config.wayland_backend {
        WaylandBackendChoice::Auto => WaylandBackendPreference::Auto,
        WaylandBackendChoice::Mutter => WaylandBackendPreference::MutterDirect,
        WaylandBackendChoice::Portal => WaylandBackendPreference::XdgPortal,
    };
    let allow_interactive =
        !config.unattended && matches!(config.source, HostSourceChoice::Wayland);
    let gop_size = direct_encoded_gop_size(config.fps, max_frames.is_some());
    let (req_width, req_height, scale_percent) = if config.explicit_dimensions {
        (config.width, config.height, 100)
    } else {
        // 0x0 signals the Wayland bridge to discover the native compositor display resolution
        // and apply `scale_percent` (100% for Auto/Native, 75% for Scale75, 50% for Scale50)
        // before selecting H.264 vs HEVC (>4096px).
        (0, 0, config.resolution_scale.scale_percent())
    };
    let initial_codec = if req_width > 4096 || req_height > 4096 {
        Codec::Hevc
    } else {
        Codec::H264
    };
    let initial_bitrate_kbps = if config.explicit_bitrate {
        config.bitrate_kbps
    } else if req_width > 0 && req_height > 0 {
        effective_host_bitrate_kbps(config, req_width, req_height, config.fps, initial_codec)
    } else {
        // Start with a generous bitrate before the bridge reports native stream dimensions;
        // adjusted immediately via `set_bitrate_kbps` once `READY` reports the exact resolution.
        effective_host_bitrate_kbps(config, 2560, 1440, config.fps, Codec::H264)
    };
    let encoded_cfg = WaylandEncodedConfig {
        width: req_width,
        height: req_height,
        scale_percent,
        fps: config.fps,
        bitrate_kbps: initial_bitrate_kbps,
        gop_size,
        max_frames,
        profile: config.profile.clone(),
        token_store_dir,
        source_types,
        cursor_mode: match config.cursor {
            CursorModeChoice::Local => PortalCursorMode::Hidden,
            CursorModeChoice::Embedded => PortalCursorMode::Embedded,
        },
        allow_interactive,
        start_timeout_secs: if allow_interactive { 120 } else { 5 },
        backend_preference,
        encoder_preference,
        connector: None,
    };
    Some(
        WaylandEncodedH264Source::connect(encoded_cfg).inspect(|src| {
            if !config.explicit_bitrate {
                let actual_codec = match src.codec() {
                    quickmote_capture::DirectVideoCodec::H264 => Codec::H264,
                    quickmote_capture::DirectVideoCodec::Hevc => Codec::Hevc,
                };
                let target_kbps = effective_host_bitrate_kbps(
                    config,
                    src.info().width,
                    src.info().height,
                    config.fps,
                    actual_codec,
                );
                if target_kbps != initial_bitrate_kbps {
                    if let Some(trigger) = src.bitrate_trigger() {
                        let _ = trigger(target_kbps);
                    }
                }
            }
        }),
    )
}

fn try_connect_direct_macos_encoded(
    config: &HostCliConfig,
    max_frames: Option<u64>,
    client_prefs: ClientStreamPreferences,
    app_window: Option<MacOsAppWindowTarget>,
) -> Option<Result<MacOsEncodedCaptureSource, CaptureError>> {
    if Platform::current() != Platform::MacOs {
        return None;
    }
    if !matches!(
        config.source,
        HostSourceChoice::Auto | HostSourceChoice::MacOs
    ) {
        return None;
    }
    if !matches!(
        config.encoder,
        EncoderChoice::Auto | EncoderChoice::VideoToolbox
    ) {
        return None;
    }

    let gop_size = direct_encoded_gop_size(config.fps, max_frames.is_some());
    let (req_width, req_height, scale_percent) = if app_window.is_some() {
        (0, 0, 100)
    } else {
        resolve_macos_capture_bounds(config, client_prefs)
    };
    let prefer_hevc = std::env::var("QUICKMOTE_PREFER_HEVC").map_or(true, |v| v.trim() != "0");
    let (requested_codec, initial_codec) =
        select_macos_encoded_codec_request(prefer_hevc, req_width, req_height);
    let narrowed_by_client = !config.explicit_dimensions
        && (req_width < DEFAULT_MACOS_MAX_CAPTURE_WIDTH
            || req_height < DEFAULT_MACOS_MAX_CAPTURE_HEIGHT);
    let initial_bitrate_kbps = if config.explicit_bitrate {
        config.bitrate_kbps
    } else if (config.explicit_dimensions || narrowed_by_client) && req_width > 0 && req_height > 0
    {
        effective_host_bitrate_kbps(config, req_width, req_height, config.fps, initial_codec)
    } else {
        effective_host_bitrate_kbps(config, 2560, 1440, config.fps, initial_codec)
    };

    let fit_height_ultrawide =
        app_window.is_none() && should_fit_height_ultrawide_macos(config, client_prefs);
    let encoded_cfg = MacOsEncodedConfig {
        width: req_width,
        height: req_height,
        scale_percent,
        fps: config.fps,
        codec: requested_codec,
        bitrate_kbps: initial_bitrate_kbps,
        gop_size,
        display_id: config.display_id,
        window_id: app_window.map(|w| w.window_id),
        max_frames,
        capture_bin: None,
        start_timeout_secs: 10,
        show_cursor: config.cursor == CursorModeChoice::Embedded,
        capture_audio: app_window.is_some(),
        fit_height_ultrawide,
    };

    Some(
        MacOsEncodedCaptureSource::connect(encoded_cfg).inspect(|src| {
            if !config.explicit_bitrate {
                let actual_codec = match src.codec() {
                    DirectVideoCodec::H264 => Codec::H264,
                    DirectVideoCodec::Hevc => Codec::Hevc,
                };
                let target_kbps = effective_host_bitrate_kbps(
                    config,
                    src.info().width,
                    src.info().height,
                    config.fps,
                    actual_codec,
                );
                if target_kbps != initial_bitrate_kbps {
                    if let Some(trigger) = src.bitrate_trigger() {
                        let _ = trigger(target_kbps);
                    }
                }
            }
        }),
    )
}

const HOST_ABR_INTERVAL: Duration = Duration::from_millis(500);
const HOST_ABR_MIN_BITRATE_FLOOR_KBPS: u32 = 2_000;
const HOST_ABR_BACKLOG_LOW_WATER_BYTES: usize = 1024 * 1024;
const HOST_ABR_CLEAN_INTERVALS_FOR_RAMP: u32 = 3;
const HOST_ABR_SEVERE_BACKOFF_PCT: u64 = 78;
const HOST_ABR_MILD_BACKOFF_PCT: u64 = 88;
const HOST_ABR_BACKOFF_COOLDOWN_INTERVALS: u32 = 1;

const KEYFRAME_MIN_INTERVAL_NORMAL: Duration = Duration::from_millis(100);
const KEYFRAME_MIN_INTERVAL_STORM: Duration = Duration::from_millis(250);
const KEYFRAME_STORM_WINDOW: Duration = Duration::from_millis(1_000);
const KEYFRAME_STORM_THRESHOLD: usize = 4;

/// Storm-guarded forced-keyframe throttle.
///
/// Permits snappy `100 ms` minimum spacing for isolated packet-loss recovery, and automatically
/// widens to `250 ms` whenever `>= 4` keyframes have been forced within the last `1000 ms` to
/// prevent IDR storm loops.
struct KeyframeThrottle {
    recent_forced: VecDeque<Instant>,
}

impl KeyframeThrottle {
    fn new() -> Self {
        Self {
            recent_forced: VecDeque::with_capacity(8),
        }
    }

    fn allow_and_record(&mut self, now: Instant) -> bool {
        while let Some(&oldest) = self.recent_forced.front() {
            if now.saturating_duration_since(oldest) >= KEYFRAME_STORM_WINDOW {
                self.recent_forced.pop_front();
            } else {
                break;
            }
        }

        let min_interval = if self.recent_forced.len() >= KEYFRAME_STORM_THRESHOLD {
            KEYFRAME_MIN_INTERVAL_STORM
        } else {
            KEYFRAME_MIN_INTERVAL_NORMAL
        };

        let allowed = self
            .recent_forced
            .back()
            .is_none_or(|&prev| now.saturating_duration_since(prev) >= min_interval);
        if allowed {
            self.recent_forced.push_back(now);
        }
        allowed
    }
}

/// Live host-side AIMD bitrate controller for direct hardware H.264/HEVC streaming.
///
/// Reacts to QUIC packet loss, send-buffer backpressure, and network `PacketLoss` keyframe
/// requests over WAN/Wi-Fi links (ignoring client-side `ClientBackpressure` skips) using gentle
/// multiplicative backoff (`-22%` severe / `-12%` mild) with a 1-interval backoff cooldown so
/// consecutive 500 ms ticks do not double-penalize the same in-flight congestion event, then
/// recovers cleanly toward the configured maximum bitrate once consecutive intervals complete with
/// zero loss.
#[derive(Debug, Clone)]
pub struct LiveHostAbrState {
    min_bitrate_kbps: u32,
    max_bitrate_kbps: u32,
    current_bitrate_kbps: u32,
    prev_sent_packets: u64,
    prev_lost_packets: u64,
    prev_congestion_events: u64,
    prev_keyframe_requests: u64,
    clean_intervals: u32,
    backoff_cooldown: u32,
}

impl LiveHostAbrState {
    /// Creates a new [`LiveHostAbrState`] anchored at `initial_bitrate_kbps` and `initial_stats`.
    #[must_use]
    pub fn new(initial_bitrate_kbps: u32, initial_stats: HostTransportStats) -> Self {
        let max_bitrate_kbps = initial_bitrate_kbps.max(500);
        let min_bitrate_kbps = HOST_ABR_MIN_BITRATE_FLOOR_KBPS.min(max_bitrate_kbps);
        Self {
            min_bitrate_kbps,
            max_bitrate_kbps,
            current_bitrate_kbps: max_bitrate_kbps,
            prev_sent_packets: initial_stats.sent_packets,
            prev_lost_packets: initial_stats.lost_packets,
            prev_congestion_events: initial_stats.congestion_events,
            prev_keyframe_requests: 0,
            clean_intervals: 0,
            backoff_cooldown: 0,
        }
    }

    /// Returns the current target bitrate in kilobits per second.
    #[must_use]
    pub const fn current_bitrate_kbps(&self) -> u32 {
        self.current_bitrate_kbps
    }

    /// Returns the minimum bitrate floor in kilobits per second.
    #[must_use]
    pub const fn min_bitrate_kbps(&self) -> u32 {
        self.min_bitrate_kbps
    }

    /// Evaluates the latest transport counters and cumulative network keyframe requests, returning
    /// `Some((prev_kbps, next_kbps, loss_pct, delta_kf))` whenever the target bitrate changes.
    pub fn update(
        &mut self,
        stats: HostTransportStats,
        total_keyframe_requests: u64,
    ) -> Option<(u32, u32, f64, u64)> {
        let delta_sent = stats.sent_packets.saturating_sub(self.prev_sent_packets);
        let delta_lost = stats.lost_packets.saturating_sub(self.prev_lost_packets);
        let delta_cong = stats
            .congestion_events
            .saturating_sub(self.prev_congestion_events);
        let delta_kf = total_keyframe_requests.saturating_sub(self.prev_keyframe_requests);

        self.prev_sent_packets = stats.sent_packets;
        self.prev_lost_packets = stats.lost_packets;
        self.prev_congestion_events = stats.congestion_events;
        self.prev_keyframe_requests = total_keyframe_requests;

        let loss_pct = if delta_sent >= 10 {
            (delta_lost as f64 / delta_sent as f64) * 100.0
        } else {
            0.0
        };
        let send_backlog_high = stats.datagram_send_buffer_space < HOST_ABR_BACKLOG_LOW_WATER_BYTES;
        let severe_congestion = delta_kf >= 2 || loss_pct >= 5.0 || send_backlog_high;
        let mild_congestion =
            delta_kf >= 1 || loss_pct >= 1.5 || (delta_cong >= 2 && delta_sent >= 20);

        let prev = self.current_bitrate_kbps;
        let mut next = prev;

        if severe_congestion || mild_congestion {
            self.clean_intervals = 0;
            if self.backoff_cooldown > 0 {
                self.backoff_cooldown -= 1;
            } else {
                let scale_num = if severe_congestion {
                    HOST_ABR_SEVERE_BACKOFF_PCT
                } else {
                    HOST_ABR_MILD_BACKOFF_PCT
                };
                next = u32::try_from((u64::from(prev) * scale_num) / 100).unwrap_or(prev);

                let rtt_ms = stats.rtt.as_secs_f64() * 1000.0;
                if (loss_pct >= 1.5 || send_backlog_high) && rtt_ms >= 2.0 && stats.cwnd_bytes > 0 {
                    let bbr_kbps = ((stats.cwnd_bytes as f64) * 8.0 / rtt_ms) * 0.85;
                    if bbr_kbps.is_finite() && bbr_kbps > 0.0 {
                        let cap = bbr_kbps.round() as u32;
                        next = next.min(cap);
                    }
                }
                next = next.clamp(self.min_bitrate_kbps, self.max_bitrate_kbps);
                if next < prev {
                    self.backoff_cooldown = HOST_ABR_BACKOFF_COOLDOWN_INTERVALS;
                }
            }
        } else if delta_sent >= 10 && delta_lost == 0 && delta_kf == 0 && !send_backlog_high {
            self.backoff_cooldown = 0;
            self.clean_intervals = self.clean_intervals.saturating_add(1);
            if self.clean_intervals >= HOST_ABR_CLEAN_INTERVALS_FOR_RAMP
                && prev < self.max_bitrate_kbps
            {
                self.clean_intervals = 0;
                let step = ((self.max_bitrate_kbps - prev) / 4).clamp(1_000, 4_000);
                next = prev.saturating_add(step).min(self.max_bitrate_kbps);
            }
        } else {
            self.backoff_cooldown = self.backoff_cooldown.saturating_sub(1);
        }

        if next != prev {
            self.current_bitrate_kbps = next;
            Some((prev, next, loss_pct, delta_kf))
        } else {
            None
        }
    }
}

/// Runs a live host streaming session backed directly by an [`EncodedFrameSource`] (such as
/// [`WaylandEncodedH264Source`]), bypassing raw-frame pipes and external FFmpeg subprocesses
/// while honoring `KeyframeRequest` in-band via [`EncodedFrameSource::request_keyframe`].
///
/// Always calls [`InputInjector::release_all`] and [`InputInjector::stop`] on session exit so no
/// keys or mouse buttons remain stuck on the host.
///
/// # Errors
///
/// Returns [`M2Error`] if capture/encoding, input receiver setup, or QUIC transport fails.
pub async fn run_host_encoded_stream_with_input(
    session: HostVideoSession,
    source: Box<dyn EncodedFrameSource>,
    params: HostStreamRunParams,
    injector: Box<dyn InputInjector>,
    shutdown: Option<watch::Receiver<bool>>,
) -> Result<HostRunReport, M2Error> {
    run_host_encoded_stream_with_input_codec(
        session, source, params, injector, None, None, shutdown,
    )
    .await
}

async fn run_host_encoded_stream_with_input_codec(
    mut session: HostVideoSession,
    source: Box<dyn EncodedFrameSource>,
    params: HostStreamRunParams,
    mut injector: Box<dyn InputInjector>,
    codec_override: Option<Codec>,
    close_app_flag: Option<Arc<AtomicBool>>,
    mut shutdown: Option<watch::Receiver<bool>>,
) -> Result<HostRunReport, M2Error> {
    let HostStreamRunParams {
        video,
        max_frames,
        mut warnings,
        quality_profile: _,
        initial_bitrate_kbps: param_initial_bitrate_kbps,
    } = params;
    let effective_codec = codec_override.unwrap_or(session.negotiated().codec);
    let protocol_version = session.negotiated().version.to_string();
    let codec = effective_codec.as_str().to_string();
    let input_control_negotiated = session.input_enabled();
    let input_backend = injector.backend_kind().as_str().to_string();
    let pointer_events_received = Arc::new(AtomicU64::new(0));
    let input_events_received = Arc::new(AtomicU64::new(0));

    let (input_stop_tx, input_stop_rx) = watch::channel(false);
    let input_task = if input_control_negotiated {
        let input_rx = session.take_input_receiver()?;
        Some(spawn_host_input_pipeline(
            input_rx,
            injector,
            Arc::clone(&pointer_events_received),
            Arc::clone(&input_events_received),
            input_stop_rx,
        ))
    } else {
        let _ = injector.release_all();
        injector.stop();
        None
    };

    let packet_channel_capacity = if max_frames == 0 {
        HOST_LIVE_PACKET_CHANNEL_CAPACITY
    } else {
        HOST_PACKET_CHANNEL_CAPACITY
    };
    let (tx, mut rx) = mpsc::channel::<Result<EncodedPacket, M2Error>>(packet_channel_capacity);
    let stop_flag = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop_flag);
    let keyframe_requested = Arc::new(AtomicBool::new(false));
    let worker_keyframe = Arc::clone(&keyframe_requested);
    let encoder_backend = video.encoder_backend;
    let direct_keyframe_trigger = source.keyframe_trigger();
    let direct_bitrate_trigger = source.bitrate_trigger();
    let initial_bitrate_kbps = param_initial_bitrate_kbps
        .filter(|&kbps| kbps > 0)
        .or_else(|| source.initial_bitrate_kbps());
    let direct_stop_trigger = source.stop_trigger();
    let direct_resize_trigger = source.resize_trigger();
    let allow_resize = input_control_negotiated
        && session
            .negotiated()
            .active_features
            .contains(FeatureFlags::APPS_SESSION)
        && (source.info().kind == CaptureSourceKind::LinuxIsolatedKiosk
            || direct_resize_trigger.is_some());
    let (resize_tx, mut resize_rx) = watch::channel(None);
    let mut source = source;

    let audio_task = if session.app_audio_enabled() {
        source.take_audio_rx().map(|audio_rx| {
            let audio_sender = session.audio_sender();
            let audio_stop = Arc::clone(&stop_flag);
            std::thread::spawn(move || {
                const MAX_WIRE_AUDIO_PAYLOAD: usize =
                    TAILSCALE_SAFE_DATAGRAM_BYTES - AUDIO_DATAGRAM_HEADER_LEN;
                let mut sequence = 0u64;
                while !audio_stop.load(Ordering::Relaxed) {
                    match audio_rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(pkt) => {
                            if pkt.payload.is_empty() || pkt.payload.len() > MAX_WIRE_AUDIO_PAYLOAD
                            {
                                continue;
                            }
                            let datagram = AudioDatagram {
                                stream_id: 1,
                                window_id: 1,
                                sequence,
                                sample_rate_hz: pkt.sample_rate_hz,
                                channels: pkt.channels,
                                payload: pkt.payload,
                            };
                            sequence = sequence.saturating_add(1);
                            if let Err(err) = audio_sender.send_audio_datagram(&datagram) {
                                if err.is_connection_lost() {
                                    break;
                                }
                            }
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
        })
    } else {
        None
    };

    let negotiated_codec = effective_codec;
    let worker = tokio::task::spawn_blocking(move || {
        let mut emitted_count = 0u64;
        let mut keyframe_throttle = KeyframeThrottle::new();
        let mut last_resize = None::<Instant>;

        while !worker_stop.load(Ordering::Relaxed)
            && (max_frames == 0 || emitted_count < max_frames)
        {
            if allow_resize
                && resize_rx.has_changed().unwrap_or(false)
                && last_resize.is_none_or(|t| t.elapsed() >= Duration::from_millis(150))
            {
                let pending = *resize_rx.borrow_and_update();
                if let Some((w, h)) = pending {
                    last_resize = Some(Instant::now());
                    let _ = source.request_resize(w, h);
                }
            }
            if worker_keyframe.swap(false, Ordering::AcqRel)
                && keyframe_throttle.allow_and_record(Instant::now())
            {
                let _ = source.request_keyframe();
            }

            match source.next_encoded_frame() {
                Ok(frame) => {
                    emitted_count = emitted_count.saturating_add(1);
                    let packet = EncodedPacket {
                        sequence: frame.sequence,
                        codec: negotiated_codec,
                        backend: encoder_backend,
                        is_keyframe: frame.is_keyframe,
                        capture_start_us: frame.capture_start_us,
                        capture_done_us: frame.capture_done_us,
                        encode_start_us: frame.encode_start_us,
                        encode_done_us: frame.encode_done_us,
                        payload: frame.payload,
                    };
                    if tx.blocking_send(Ok(packet)).is_err() {
                        break;
                    }
                }
                Err(CaptureError::EndOfStream) => break,
                Err(err) => {
                    let _ = tx.blocking_send(Err(M2Error::Capture(err)));
                    break;
                }
            }
        }

        source.stop();
    });

    let mut encoded_shutdown_guard = EncodedStreamShutdownGuard {
        stop_flag: Arc::clone(&stop_flag),
        direct_stop_trigger: direct_stop_trigger.as_ref().map(Arc::clone),
        disarmed: false,
    };

    let mut frames_sent = 0u64;
    let mut datagrams_sent = 0u64;
    let keyframe_requests_handled = Arc::new(AtomicU64::new(0));
    let network_keyframe_requests = Arc::new(AtomicU64::new(0));
    let mut direct_keyframe_throttle = KeyframeThrottle::new();
    let client_ended = Arc::new(AtomicBool::new(false));
    let control_ended_notify = Arc::new(Notify::new());
    let control_warnings = Arc::new(Mutex::new(Vec::<String>::new()));
    let (control_stop_tx, mut control_stop_rx) = watch::channel(false);
    let control_task = session.take_control_session().map(|mut ctrl_session| {
        let kf_handled = Arc::clone(&keyframe_requests_handled);
        let net_kf_reqs = Arc::clone(&network_keyframe_requests);
        let ctrl_stop_flag = Arc::clone(&stop_flag);
        let ctrl_client_ended = Arc::clone(&client_ended);
        let ctrl_ended_notify = Arc::clone(&control_ended_notify);
        let ctrl_warnings = Arc::clone(&control_warnings);
        let ctrl_kf_trigger = direct_keyframe_trigger.clone();
        let ctrl_resize_trigger = direct_resize_trigger.clone();
        let ctrl_kf_flag = Arc::clone(&keyframe_requested);
        let ctrl_close_app_flag = close_app_flag.clone();
        tokio::spawn(async move {
            let mut keyframe_throttle = KeyframeThrottle::new();
            loop {
                tokio::select! {
                    biased;
                    changed = control_stop_rx.changed() => {
                        if changed.is_err() || *control_stop_rx.borrow() {
                            break;
                        }
                    }
                    ctrl = ctrl_session.handle_control_once() => {
                        match ctrl {
                            Ok(HostControlEvent::KeyframeRequested { reason, .. }) => {
                                kf_handled.fetch_add(1, Ordering::Relaxed);
                                if reason == KeyframeRequestReason::PacketLoss {
                                    net_kf_reqs.fetch_add(1, Ordering::Relaxed);
                                }
                                if let Some(trigger) = ctrl_kf_trigger.as_ref() {
                                    if keyframe_throttle.allow_and_record(Instant::now()) {
                                        let trigger_fn = Arc::clone(trigger);
                                        drop(tokio::task::spawn_blocking(move || {
                                            let _ = trigger_fn();
                                        }));
                                    }
                                } else {
                                    ctrl_kf_flag.store(true, Ordering::Release);
                                }
                            }
                            Ok(HostControlEvent::Other(ControlMessage::AppsEnvelope {
                                version: 1,
                                tlvs,
                            })) => {
                                if allow_resize {
                                    if let Some((w, h)) =
                                        tlvs.iter().rev().find_map(crate::apps_cli::parse_resize_request)
                                    {
                                        if let Some(trigger) = ctrl_resize_trigger.as_ref() {
                                            let trigger_fn = Arc::clone(trigger);
                                            drop(tokio::task::spawn_blocking(move || {
                                                let _ = trigger_fn(w, h);
                                            }));
                                        } else {
                                            let _ = resize_tx.send(Some((w, h)));
                                        }
                                    }
                                }
                                if tlvs.iter().any(crate::apps_cli::is_close_app_request) {
                                    if let Some(flag) = ctrl_close_app_flag.as_ref() {
                                        flag.store(true, Ordering::Release);
                                        ctrl_client_ended.store(true, Ordering::Release);
                                        ctrl_stop_flag.store(true, Ordering::Relaxed);
                                        ctrl_ended_notify.notify_one();
                                        break;
                                    }
                                }
                            }
                            Ok(HostControlEvent::SessionEnded { reason })
                            | Ok(HostControlEvent::Other(ControlMessage::SessionCancel {
                                reason,
                            })) => {
                                let clean = sanitize_text(&reason);
                                eprintln!("Host session ended by client: {clean}");
                                if !is_expected_session_end_reason(&clean) {
                                    let mut guard = ctrl_warnings
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    push_runtime_warning(
                                        &mut guard,
                                        &format!("Client ended session: {clean}"),
                                    );
                                }
                                ctrl_client_ended.store(true, Ordering::Release);
                                ctrl_stop_flag.store(true, Ordering::Relaxed);
                                ctrl_ended_notify.notify_one();
                                break;
                            }
                            Ok(HostControlEvent::PingReplied { .. }
                                | HostControlEvent::NackRequested { .. }
                                | HostControlEvent::Other(_)) => {}
                            Err(err) => {
                                let clean = sanitize_text(&err.to_string());
                                eprintln!("Host session ended (control stream): {clean}");
                                if !matches!(err, TransportError::SessionEnded(_)) {
                                    let mut guard = ctrl_warnings
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    push_runtime_warning(
                                        &mut guard,
                                        &format!("Host control stream ended: {clean}"),
                                    );
                                }
                                ctrl_client_ended.store(true, Ordering::Release);
                                ctrl_stop_flag.store(true, Ordering::Relaxed);
                                ctrl_ended_notify.notify_one();
                                break;
                            }
                        }
                    }
                }
            }
            ctrl_session
        })
    });
    let mut worker_error: Option<M2Error> = None;
    let mut live_abr = if max_frames == 0 {
        initial_bitrate_kbps.and_then(|kbps| {
            direct_bitrate_trigger
                .as_ref()
                .map(|_| LiveHostAbrState::new(kbps, session.transport_stats()))
        })
    } else {
        None
    };
    let mut abr_tick = tokio::time::interval(HOST_ABR_INTERVAL);
    abr_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    abr_tick.tick().await;

    loop {
        if client_ended.load(Ordering::Acquire) {
            break;
        }
        tokio::select! {
            maybe_pkt = rx.recv() => {
                match maybe_pkt {
                    Some(Ok(packet)) => {
                        match session.send_video_packet_paced(&packet).await {
                            Ok(dgrams) => {
                                frames_sent = frames_sent.saturating_add(1);
                                datagrams_sent = datagrams_sent.saturating_add(dgrams as u64);
                            }
                            Err(err) if !err.is_connection_lost() => {
                                push_runtime_warning(
                                    &mut warnings,
                                    &format!(
                                        "Transient video datagram send error (skipping frame): {err}"
                                    ),
                                );
                                if let Some(trigger) = direct_keyframe_trigger.as_ref() {
                                    if direct_keyframe_throttle.allow_and_record(Instant::now()) {
                                        let trigger_fn = Arc::clone(trigger);
                                        drop(tokio::task::spawn_blocking(move || {
                                            let _ = trigger_fn();
                                        }));
                                    }
                                } else {
                                    keyframe_requested.store(true, Ordering::Release);
                                }
                            }
                            Err(err) => {
                                let clean = sanitize_text(&err.to_string());
                                eprintln!("Host session ended (video transport): {clean}");
                                if !matches!(err, TransportError::SessionEnded(_)) {
                                    push_runtime_warning(
                                        &mut warnings,
                                        &format!("Host video transport ended: {clean}"),
                                    );
                                }
                                client_ended.store(true, Ordering::Release);
                                stop_flag.store(true, Ordering::Relaxed);
                                break;
                            }
                        }
                    }
                    Some(Err(err)) => {
                        stop_flag.store(true, Ordering::Relaxed);
                        worker_error = Some(err);
                        break;
                    }
                    None => break,
                }
            }
            () = control_ended_notify.notified() => {
                break;
            }
            _ = abr_tick.tick(), if live_abr.is_some() => {
                if let (Some(abr), Some(trigger)) = (live_abr.as_mut(), direct_bitrate_trigger.as_ref()) {
                    let stats = session.transport_stats();
                    if let Some((prev_kbps, next_kbps, loss_pct, delta_kf)) =
                        abr.update(stats, network_keyframe_requests.load(Ordering::Relaxed))
                    {
                        let rtt_ms = stats.rtt.as_secs_f64() * 1000.0;
                        eprintln!(
                            "Host ABR bitrate adjusted: {prev_kbps} -> {next_kbps} kbps (loss={loss_pct:.1}%, net_kf_req={delta_kf}, rtt={rtt_ms:.1}ms)"
                        );
                        let trigger_fn = Arc::clone(trigger);
                        let restored_full = next_kbps > prev_kbps && next_kbps >= abr.max_bitrate_kbps;
                        let kf_trigger = restored_full
                            .then(|| direct_keyframe_trigger.as_ref().map(Arc::clone))
                            .flatten();
                        drop(tokio::task::spawn_blocking(move || {
                            let _ = trigger_fn(next_kbps);
                            if let Some(kf_fn) = kf_trigger {
                                let _ = kf_fn();
                            }
                        }));
                    }
                }
            }
            () = wait_for_shutdown(&mut shutdown) => {
                stop_flag.store(true, Ordering::Relaxed);
                break;
            }
        }
    }

    encoded_shutdown_guard.disarmed = true;
    stop_flag.store(true, Ordering::Relaxed);
    if let Some(stop) = direct_stop_trigger.as_ref() {
        let stop_fn = Arc::clone(stop);
        let _ = tokio::task::spawn_blocking(move || {
            stop_fn();
        })
        .await;
    }
    drop(rx);
    let _ = worker.await;
    if let Some(handle) = audio_task {
        let _ = tokio::task::spawn_blocking(move || {
            let _ = handle.join();
        })
        .await;
    }

    if let Some(err) = worker_error {
        let _ = control_stop_tx.send(true);
        if let Some(handle) = control_task {
            if let Ok(mut ctrl) = handle.await {
                let _ = ctrl.send_session_end("host pipeline error").await;
            }
        }
        let _ = input_stop_tx.send(true);
        session.close();
        if let Some(handle) = input_task {
            let _ = handle.await;
        }
        return Err(err);
    }

    if !client_ended.load(Ordering::Acquire) {
        let drain_deadline =
            tokio::time::Instant::now() + Duration::from_millis(HOST_PRE_END_DRAIN_MS);
        tokio::select! {
            () = tokio::time::sleep_until(drain_deadline) => {}
            () = control_ended_notify.notified() => {}
        }
    }

    let _ = control_stop_tx.send(true);
    let recovered_control = if let Some(handle) = control_task {
        handle.await.ok()
    } else {
        None
    };

    {
        let extra = control_warnings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for warning in extra.iter() {
            push_runtime_warning(&mut warnings, warning);
        }
    }

    if !client_ended.load(Ordering::Acquire) {
        if let Some(mut ctrl) = recovered_control {
            let _ = ctrl.send_session_end("stream complete").await;
            let close_deadline =
                tokio::time::Instant::now() + Duration::from_millis(HOST_POST_END_CLOSE_WAIT_MS);
            loop {
                tokio::select! {
                    () = tokio::time::sleep_until(close_deadline) => break,
                    res = ctrl.handle_control_once() => {
                        match res {
                            Ok(HostControlEvent::PingReplied { .. }
                            | HostControlEvent::NackRequested { .. }
                            | HostControlEvent::Other(_)) => {}
                            Ok(HostControlEvent::KeyframeRequested { .. }) => {
                                keyframe_requests_handled.fetch_add(1, Ordering::Relaxed);
                            }
                            Ok(HostControlEvent::SessionEnded { .. }) | Err(_) => break,
                        }
                    }
                }
            }
        }
    }

    let _ = input_stop_tx.send(true);
    let rtt_ms = session.rtt().as_secs_f64() * 1_000.0;
    session.close();
    if let Some(handle) = input_task {
        if let Ok(input_warnings) = handle.await {
            warnings.extend(input_warnings);
        }
    }

    Ok(HostRunReport {
        schema_version: SCHEMA_VERSION,
        platform: current_platform_id(),
        protocol_version,
        codec,
        encoder_backend: video.encoder_backend.as_str().to_string(),
        hardware_accelerated: video.hardware_accelerated,
        width: video.width,
        height: video.height,
        target_fps: video.fps,
        frames_sent,
        datagrams_sent,
        keyframe_requests_handled: keyframe_requests_handled.load(Ordering::Relaxed),
        rtt_ms,
        input_control_negotiated,
        input_backend,
        pointer_events_received: pointer_events_received.load(Ordering::Relaxed),
        input_events_received: input_events_received.load(Ordering::Relaxed),
        warnings,
    })
}

/// Executes the `quickmote-cli host` CLI workflow: binds [`QuicVideoServer`], prints a sanitized
/// startup banner to `stderr` (listening port and TLS SHA-256 fingerprint), accepts one client
/// session, streams video frames while injecting M3 remote input, and returns a [`HostRunReport`].
///
/// On Linux Wayland hosts, automatically prefers the single-process GPU H.264 encode pipeline
/// ([`WaylandEncodedH264Source`]) to eliminate raw-frame pipes and FFmpeg buffering, falling back
/// cleanly to [`WaylandPortalFrameSource`] + [`FfmpegH264Encoder`] when GStreamer H.264 plugins
/// are unavailable.
///
/// # Errors
///
/// Returns [`M2Error`] if capture, encoder setup, input injector setup, bind policy validation,
/// or QUIC streaming fails.
enum HostPipelineChoice {
    DirectEncoded(Box<dyn EncodedFrameSource>),
    RawAndEncoder {
        source: Box<dyn FrameSource + Send>,
        encoder: Box<dyn VideoEncoder + Send>,
    },
}

#[derive(Debug, Clone)]
struct MacOsAppCloseContext {
    owner_pid: i32,
    query: String,
    bundle_id: String,
    launched_by_session: bool,
}

#[derive(Default, Clone)]
struct MacOsAppSessionRegistry {
    counts: Arc<Mutex<std::collections::HashMap<i32, usize>>>,
}

impl MacOsAppSessionRegistry {
    fn register(&self, pid: i32) {
        let mut guard = self
            .counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard.entry(pid).or_insert(0) += 1;
    }

    fn unregister_and_remaining(&self, pid: i32) -> usize {
        let mut guard = self
            .counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match guard.get_mut(&pid) {
            Some(count) if *count > 1 => {
                *count -= 1;
                *count
            }
            Some(_) => {
                guard.remove(&pid);
                0
            }
            None => 0,
        }
    }
}

/// Decides whether a macOS Seamless App should be politely terminated via
/// `NSRunningApplication.terminate()` after the client closes its viewer window.
#[must_use]
pub(crate) fn should_terminate_macos_app_on_close(
    close_requested: bool,
    launched_by_session: bool,
    remaining_active_sessions: usize,
    live_window_count: usize,
    bundle_id: &str,
) -> bool {
    if !close_requested || !launched_by_session || remaining_active_sessions > 0 {
        return false;
    }
    if live_window_count > 1 {
        return false;
    }
    let lower = bundle_id.trim().to_ascii_lowercase();
    if lower.is_empty()
        || lower == "com.apple.finder"
        || lower.starts_with("io.quickmote.")
        || lower.starts_with("dev.quickmote.")
    {
        return false;
    }
    true
}

struct PreparedHostPipeline {
    pipeline: HostPipelineChoice,
    injector: Box<dyn InputInjector>,
    video_params: VideoStreamParams,
    initial_bitrate_kbps: Option<u32>,
    host_offer: NegotiationOffer,
    active_codec: Codec,
    pipeline_label: String,
    offer_touchpad: bool,
    warnings: Vec<String>,
    macos_app_close: Option<MacOsAppCloseContext>,
}

struct AppsHostSessionContext {
    peer_fp: Option<DeviceFingerprint>,
    client_prefs: ClientStreamPreferences,
}

enum ResolvedHostSession {
    Desktop(Box<PreparedHostPipeline>),
    Apps(AppsHostSessionContext),
}

fn build_host_offer_for_config(
    config: &HostCliConfig,
    offer_touchpad: bool,
    active_codec: Codec,
) -> NegotiationOffer {
    let offer_input = config.input != InputInjectorChoice::None;
    let mut host_offer = negotiation_offer_for_codec(offer_input, offer_touchpad, active_codec);
    host_offer.features = host_offer.features.union(FeatureFlags::CLIPBOARD_TEXT);
    if config.cursor != CursorModeChoice::Local {
        host_offer.features = FeatureFlags::from_bits(
            host_offer.features.bits() & !FeatureFlags::CLIENT_CURSOR.bits(),
        );
    }
    host_offer
}

enum DirectEncodedAttempt {
    Connected {
        source: Box<dyn EncodedFrameSource>,
        video_params: VideoStreamParams,
        label: String,
    },
    Unavailable {
        warning: String,
        wayland_fallback: bool,
    },
    Skipped,
}

fn build_host_pipeline_for_session(
    config: &HostCliConfig,
    max_frames: Option<u64>,
    client_prefs: ClientStreamPreferences,
) -> Result<PreparedHostPipeline, M2Error> {
    build_host_pipeline_for_session_with_window(config, max_frames, client_prefs, None)
}

fn build_host_pipeline_for_session_with_window(
    config: &HostCliConfig,
    max_frames: Option<u64>,
    client_prefs: ClientStreamPreferences,
    app_window: Option<MacOsAppWindowTarget>,
) -> Result<PreparedHostPipeline, M2Error> {
    let mut warnings = Vec::new();
    let direct_attempt = if let Some(res) = try_connect_direct_wayland_encoded(config, max_frames) {
        match res {
            Ok(direct_source) => {
                let kind = direct_source.encoder_kind();
                let backend = direct_encoder_backend_kind(kind);
                let actual_info = direct_source.info();
                let video_params = VideoStreamParams {
                    width: actual_info.width,
                    height: actual_info.height,
                    fps: actual_info.fps.max(1),
                    encoder_backend: backend,
                    hardware_accelerated: kind.is_hardware(),
                };
                DirectEncodedAttempt::Connected {
                    source: Box::new(direct_source),
                    video_params,
                    label: format!("direct-gst:{}", kind.as_str()),
                }
            }
            Err(err) => DirectEncodedAttempt::Unavailable {
                warning: format!(
                    "Direct GStreamer H.264 pipeline unavailable ({err}); falling back to raw PipeWire + FFmpeg."
                ),
                wayland_fallback: true,
            },
        }
    } else if let Some(res) =
        try_connect_direct_macos_encoded(config, max_frames, client_prefs, app_window)
    {
        match res {
            Ok(direct_source) => {
                let actual_info = direct_source.info();
                let hardware_accelerated = direct_source.is_hardware_accelerated();
                let video_params = VideoStreamParams {
                    width: actual_info.width,
                    height: actual_info.height,
                    fps: actual_info.fps.max(1),
                    encoder_backend: EncoderBackendKind::VideoToolbox,
                    hardware_accelerated,
                };
                DirectEncodedAttempt::Connected {
                    source: Box::new(direct_source),
                    video_params,
                    label: "direct-vt:videotoolbox".to_string(),
                }
            }
            Err(err) => {
                if app_window.is_some()
                    && (matches!(err, CaptureError::HeadlessNoVirtualOutput(_))
                        || matches!(&err, CaptureError::BackendUnavailable(detail) if detail.contains("ScreenCaptureKit")))
                {
                    return Err(M2Error::Capture(err));
                }
                DirectEncodedAttempt::Unavailable {
                    warning: format!(
                        "Direct macOS VideoToolbox capture-encode pipeline unavailable ({err}); falling back to raw ScreenCaptureKit + encoder."
                    ),
                    wayland_fallback: false,
                }
            }
        }
    } else {
        DirectEncodedAttempt::Skipped
    };

    let (pipeline, video_params, pipeline_label, initial_bitrate_kbps) = match direct_attempt {
        DirectEncodedAttempt::Connected {
            source,
            video_params,
            label,
        } => {
            let direct_bitrate = source.initial_bitrate_kbps();
            (
                HostPipelineChoice::DirectEncoded(source),
                video_params,
                label,
                direct_bitrate,
            )
        }
        fallback => {
            let mut wayland_fallback = false;
            if let DirectEncodedAttempt::Unavailable {
                warning,
                wayland_fallback: is_wayland,
            } = fallback
            {
                warnings.push(sanitize_text(&warning));
                wayland_fallback = is_wayland;
            }
            let (source, src_warnings) = build_host_source(config, client_prefs, app_window)?;
            warnings.extend(src_warnings);
            let actual_info = source.source_info().clone();
            let actual_dimensions = VideoDimensions::new(actual_info.width, actual_info.height)?;
            let input_format = convert_pixel_format(actual_info.pixel_format);
            let target_fps = actual_info.fps.max(1);
            let target_codec = if actual_info.width > 4096 || actual_info.height > 4096 {
                Codec::Hevc
            } else {
                Codec::H264
            };
            let bitrate_kbps = effective_host_bitrate_kbps(
                config,
                actual_info.width,
                actual_info.height,
                target_fps,
                target_codec,
            );
            let enc_config = EncoderConfig {
                dimensions: actual_dimensions,
                fps: target_fps,
                bitrate_kbps,
                keyframe_interval: host_keyframe_interval(target_fps),
                input_format,
                vaapi_device: None,
            };
            let BuiltEncoder {
                encoder,
                negotiated: negotiated_encoder,
                warnings: enc_warnings,
            } = build_encoder(config.encoder, enc_config)?;
            warnings.extend(enc_warnings);
            let video_params = VideoStreamParams {
                width: actual_info.width,
                height: actual_info.height,
                fps: target_fps,
                encoder_backend: negotiated_encoder.backend,
                hardware_accelerated: negotiated_encoder.backend.is_hardware(),
            };
            let label = if wayland_fallback {
                format!("ffmpeg:{}", negotiated_encoder.backend.as_str())
            } else {
                format!(
                    "{}:{}",
                    actual_info.kind.as_str(),
                    negotiated_encoder.backend.as_str()
                )
            };
            (
                HostPipelineChoice::RawAndEncoder { source, encoder },
                video_params,
                label,
                Some(bitrate_kbps),
            )
        }
    };

    let captured_macos_display_id = match &pipeline {
        HostPipelineChoice::RawAndEncoder { source, .. } => {
            parse_macos_source_display_id(&source.source_info().display_id)
        }
        HostPipelineChoice::DirectEncoded(src) => {
            parse_macos_source_display_id(&src.info().display_id)
        }
    };

    let (injector, input_warnings) = build_host_input_injector(
        config,
        video_params.width,
        video_params.height,
        captured_macos_display_id,
        app_window,
    )?;
    warnings.extend(input_warnings);

    let offer_touchpad =
        config.input != InputInjectorChoice::None && injector.supports_touchpad_multitouch();
    let active_codec = match &pipeline {
        HostPipelineChoice::DirectEncoded(src) => match src.codec() {
            quickmote_capture::DirectVideoCodec::H264 => Codec::H264,
            quickmote_capture::DirectVideoCodec::Hevc => Codec::Hevc,
        },
        HostPipelineChoice::RawAndEncoder { encoder, .. } => encoder.codec(),
    };
    let host_offer = build_host_offer_for_config(config, offer_touchpad, active_codec);

    Ok(PreparedHostPipeline {
        pipeline,
        injector,
        video_params,
        initial_bitrate_kbps,
        host_offer,
        active_codec,
        pipeline_label,
        offer_touchpad,
        warnings,
        macos_app_close: None,
    })
}

pub async fn run_host_cli(
    config: &HostCliConfig,
    mut shutdown: Option<watch::Receiver<bool>>,
) -> Result<HostRunReport, M2Error> {
    let _dimensions = VideoDimensions::new(config.width, config.height)?;
    let max_frames = (config.frames > 0).then_some(config.frames);

    let mut pending_pipeline: Option<PreparedHostPipeline>;
    let (video_params, host_offer, pipeline_label, offer_touchpad, active_codec, startup_warnings) =
        if config.serve {
            // Lazy per-session capture in `--serve` mode: bind UDP immediately so 1-step QUIC
            // pairing and incoming connections work with zero idle capture/GPU overhead. Actual
            // capture/encoder parameters (resolution, codec, hardware backend) are resolved
            // post-auth in `accept_session_or_pair_with_stream_resolver` BEFORE sending `Welcome`.
            let codec = if config.width > 4096 || config.height > 4096 {
                Codec::Hevc
            } else {
                Codec::H264
            };
            let backend = match config.encoder {
                EncoderChoice::VideoToolbox => EncoderBackendKind::VideoToolbox,
                EncoderChoice::VaApi => EncoderBackendKind::VaApi,
                EncoderChoice::Nvenc => EncoderBackendKind::Nvenc,
                EncoderChoice::X264 => EncoderBackendKind::SoftwareX264,
                EncoderChoice::Fake => EncoderBackendKind::Fake,
                EncoderChoice::Auto => {
                    if Platform::current() == Platform::MacOs {
                        EncoderBackendKind::VideoToolbox
                    } else {
                        EncoderBackendKind::SoftwareX264
                    }
                }
            };
            let vp = VideoStreamParams {
                width: config.width,
                height: config.height,
                fps: config.fps,
                encoder_backend: backend,
                hardware_accelerated: backend.is_hardware(),
            };
            let offer_tp = config.input != InputInjectorChoice::None;
            let offer = build_host_offer_for_config(config, offer_tp, codec);
            pending_pipeline = None;
            (
                vp,
                offer,
                format!("lazy-serve:{}", backend.as_str()),
                offer_tp,
                codec,
                Vec::new(),
            )
        } else {
            let prepared = build_host_pipeline_for_session(
                config,
                max_frames,
                ClientStreamPreferences::default(),
            )?;
            let vp = prepared.video_params.clone();
            let offer = prepared.host_offer.clone();
            let label = prepared.pipeline_label.clone();
            let offer_tp = prepared.offer_touchpad;
            let codec = prepared.active_codec;
            let init_warnings = prepared.warnings.clone();
            pending_pipeline = Some(prepared);
            (vp, offer, label, offer_tp, codec, init_warnings)
        };

    let offer_input = config.input != InputInjectorChoice::None;
    let network_policy = if config.allow_loopback {
        NetworkPolicy::TailscaleOrLoopback
    } else {
        NetworkPolicy::TailscaleOnly
    };
    let timeouts = TransportTimeouts::with_idle_timeout_secs(config.idle_timeout_secs);

    let trust_enforced = config.require_trust || config.config_dir.is_some();
    let trust_store_dir = if trust_enforced {
        let dir = match config.config_dir.as_deref() {
            Some(explicit) => explicit.to_path_buf(),
            None => default_config_dir()?,
        };
        Some(dir)
    } else {
        None
    };

    let server = if let Some(ref cfg_dir) = trust_store_dir {
        let identity = load_or_create_identity(
            &StorageMode::Persistent {
                dir: cfg_dir.clone(),
            },
            "quickmote-host",
        )?;
        let tls_id = EphemeralIdentity::from_der(identity.cert_der, identity.key_der)?;
        QuicVideoServer::bind_with_identity(
            config.bind,
            HostStreamConfig {
                offer: host_offer,
                video: video_params.clone(),
                network_policy,
            },
            timeouts,
            tls_id,
            ClientAuthPolicy::AcceptAnyClientCert,
        )?
    } else {
        QuicVideoServer::bind_with_timeouts(
            config.bind,
            HostStreamConfig {
                offer: host_offer,
                video: video_params.clone(),
                network_policy,
            },
            timeouts,
        )?
    };

    let bound_port = server.local_addr()?.port();
    let fingerprint = server.fingerprint();
    let touchpad_label = if offer_touchpad {
        if Platform::current() == Platform::MacOs {
            "macos-gestures"
        } else {
            "uinput-multitouch"
        }
    } else {
        "fallback-gestures"
    };
    let cursor_label = match config.cursor {
        CursorModeChoice::Local => "local-0ms",
        CursorModeChoice::Embedded => "embedded",
    };
    let idle_label = format_idle_timeout_label(config.idle_timeout_secs);
    let auth_label = if trust_enforced {
        "mutual-tls-trust-store"
    } else {
        "ephemeral-prototype"
    };
    eprintln!(
        "Quickmote M2 host ready ({pipeline_label}, auth={auth_label}, cursor={cursor_label}, touchpad={touchpad_label}, idle_timeout={idle_label})"
    );
    for warning in &startup_warnings {
        eprintln!("warning: {warning}");
    }
    eprintln!("Listening on port {bound_port} (policy={network_policy})");
    eprintln!("TLS SHA-256 fingerprint: {fingerprint}");
    eprintln!("QUICKMOTE_HOST_EVENT ready port={bound_port} fingerprint={fingerprint}");

    let mut lifecycle = HostLifecycleManager::with_default_grace(
        SafeLiveHostStateBackend::new(video_params.width, video_params.height, video_params.fps),
        HostRestoreSettings::default(),
    );

    let mut last_report: Option<HostRunReport> = None;

    let (bg_shutdown_tx, bg_shutdown_rx) = watch::channel(false);
    let bg_shutdown_forwarder = shutdown.clone().map(|outer| {
        let tx = bg_shutdown_tx.clone();
        tokio::spawn(async move {
            let mut opt = Some(outer);
            wait_for_shutdown(&mut opt).await;
            let _ = tx.send(true);
        })
    });
    let mut bg_apps_tasks: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    let active_macos_apps = MacOsAppSessionRegistry::default();

    loop {
        bg_apps_tasks.retain(|h| !h.is_finished());
        if shutdown.as_ref().is_some_and(|rx| *rx.borrow()) {
            break;
        }

        let prebuilt_for_accept = pending_pipeline.take();
        let cfg_for_accept = config.clone();
        let resolve_stream =
            move |peer_fp: Option<quickmote_transport::CertificateFingerprint>,
                  client_offer: &NegotiationOffer,
                  client_prefs: ClientStreamPreferences| {
                let is_apps_session = client_offer.max_version >= ProtocolVersion::V1_1
                    && client_offer.features.contains(FeatureFlags::APPS_SESSION);
                let dev_fp =
                    peer_fp.and_then(|fp| DeviceFingerprint::parse_hex(&fp.to_hex_colon()).ok());
                async move {
                    if is_apps_session {
                        // Never sync the physical desktop clipboard into a private kiosk.
                        let mut apps_offer =
                            negotiation_offer_for_apps(offer_input, false, active_codec);
                        if !app_client_cursor_available(cfg_for_accept.source).await {
                            apps_offer.features = FeatureFlags::from_bits(
                                apps_offer.features.bits() & !FeatureFlags::CLIENT_CURSOR.bits(),
                            );
                        }
                        let minimal_video = VideoStreamParams {
                            width: 64,
                            height: 64,
                            fps: 1,
                            encoder_backend: EncoderBackendKind::Fake,
                            hardware_accelerated: false,
                        };
                        return Ok((
                            apps_offer,
                            minimal_video,
                            ResolvedHostSession::Apps(AppsHostSessionContext {
                                peer_fp: dev_fp,
                                client_prefs,
                            }),
                        ));
                    }

                    let prepared = if let Some(prebuilt) = prebuilt_for_accept {
                        prebuilt
                    } else {
                        tokio::task::spawn_blocking(move || {
                            build_host_pipeline_for_session(
                                &cfg_for_accept,
                                max_frames,
                                client_prefs,
                            )
                        })
                        .await
                        .map_err(|err| format!("host capture/encoder setup task failed: {err}"))?
                        .map_err(|err| sanitize_text(&err.to_string()))?
                    };
                    Ok((
                        prepared.host_offer.clone(),
                        prepared.video_params.clone(),
                        ResolvedHostSession::Desktop(Box::new(prepared)),
                    ))
                }
            };

        let accept_res = if let Some(ref cfg_dir) = trust_store_dir {
            let auth_dir = cfg_dir.clone();
            let pair_dir = cfg_dir.clone();
            tokio::select! {
                res = server.accept_session_or_pair_with_stream_resolver(
                    move |peer_fp, offer| {
                        let Some(fp) = peer_fp else {
                            return Err("client did not present a mutual-TLS device certificate".to_string());
                        };
                        let dev_fp = DeviceFingerprint::parse_hex(&fp.to_hex_colon())
                            .map_err(|err| format!("invalid client certificate fingerprint: {err}"))?;
                        if offer.max_version >= ProtocolVersion::V1_1
                            && offer.features.contains(FeatureFlags::APPS_SESSION)
                        {
                            let (effective_features, _, _) =
                                crate::apps_cli::authorize_live_apps_peer(
                                    &auth_dir,
                                    &dev_fp,
                                    offer.features,
                                )?;
                            Ok(effective_features
                                .union(FeatureFlags::APPS_SESSION)
                                .union(FeatureFlags::WINDOW_MULTIPLEX)
                                .union(FeatureFlags::APP_AUDIO)
                                .union(FeatureFlags::VIDEO_H264)
                                .union(FeatureFlags::VIDEO_HEVC)
                                .union(FeatureFlags::KEYFRAME_REQUEST)
                                .union(FeatureFlags::DIAGNOSTICS)
                                .union(FeatureFlags::VIDEO_FEC)
                                .union(FeatureFlags::CLIENT_CURSOR))
                        } else {
                            crate::apps_cli::authorize_live_desktop_peer(
                                &auth_dir,
                                &dev_fp,
                                offer.features,
                            )
                        }
                    },
                    move |peer_fp, peer_remote_addr, code, client_name| {
                        let Some(fp) = peer_fp else {
                            return Err("client did not present a mutual-TLS device certificate".to_string());
                        };
                        let dev_fp = DeviceFingerprint::parse_hex(&fp.to_hex_colon())
                            .map_err(|err| format!("invalid client certificate fingerprint: {err}"))?;
                        crate::m6_mvp::redeem_pending_pairing_and_trust_client(
                            &pair_dir,
                            code,
                            client_name,
                            &dev_fp,
                            Some(peer_remote_addr.ip()),
                        )
                    },
                    resolve_stream,
                ) => Some(res),
                () = wait_for_shutdown(&mut shutdown) => None,
            }
        } else {
            tokio::select! {
                res = server.accept_session_or_pair_with_stream_resolver(
                    |_peer_fp, _offer| Ok(FeatureFlags::from_bits(u32::MAX)),
                    |_fp, _remote, _code, _name| {
                        Err("in-band pairing is disabled on this host".to_string())
                    },
                    resolve_stream,
                ) => Some(res),
                () = wait_for_shutdown(&mut shutdown) => None,
            }
        };

        let Some(incoming_res) = accept_res else {
            if config.serve {
                break;
            }
            shutdown_bg_apps_tasks(&bg_shutdown_tx, bg_apps_tasks, bg_shutdown_forwarder).await;
            server.close();
            return Err(M2Error::Transport(TransportError::SessionEnded(
                "host interrupted before a client connected".to_string(),
            )));
        };

        let (session, resolved_session) = match incoming_res {
            Ok(IncomingPeerConnectionWithState::Session { session, state }) => (session, state),
            Ok(IncomingPeerConnectionWithState::Paired { client_name, .. }) => {
                let clean = sanitize_text(&client_name);
                eprintln!("QUICKMOTE_HOST_EVENT paired peer={clean}");
                continue;
            }
            Err(err) => {
                let clean = sanitize_text(&err.to_string());
                eprintln!("QUICKMOTE_HOST_EVENT rejected reason={clean}");
                if config.serve {
                    continue;
                }
                shutdown_bg_apps_tasks(&bg_shutdown_tx, bg_apps_tasks, bg_shutdown_forwarder).await;
                server.close();
                return Err(M2Error::Transport(err));
            }
        };

        let prepared_pipeline = match resolved_session {
            ResolvedHostSession::Apps(ctx) => {
                if config.serve {
                    let task_cfg = config.clone();
                    let task_dir = trust_store_dir.clone();
                    let task_macos_apps = active_macos_apps.clone();
                    let mut task_shutdown = Some(bg_shutdown_rx.clone());
                    bg_apps_tasks.push(tokio::spawn(async move {
                        handle_live_apps_host_session(
                            session,
                            ctx,
                            &task_cfg,
                            task_dir.as_deref(),
                            max_frames,
                            task_macos_apps,
                            &mut task_shutdown,
                        )
                        .await;
                    }));
                    continue;
                }
                handle_live_apps_host_session(
                    session,
                    ctx,
                    config,
                    trust_store_dir.as_deref(),
                    max_frames,
                    active_macos_apps.clone(),
                    &mut shutdown,
                )
                .await;
                break;
            }
            ResolvedHostSession::Desktop(prepared) => *prepared,
        };

        eprintln!(
            "QUICKMOTE_HOST_EVENT connected pipeline={} codec={} resolution={}x{} hw={}",
            prepared_pipeline.pipeline_label,
            prepared_pipeline.active_codec.as_str(),
            prepared_pipeline.video_params.width,
            prepared_pipeline.video_params.height,
            prepared_pipeline.video_params.hardware_accelerated,
        );

        let PreparedHostPipeline {
            pipeline: active_pipeline,
            injector: active_injector,
            video_params: active_video_params,
            initial_bitrate_kbps: active_initial_bitrate_kbps,
            warnings: active_warnings,
            ..
        } = prepared_pipeline;

        let client_id = session
            .peer_fingerprint()
            .map_or_else(|| "ephemeral-client".to_string(), |fp| fp.to_hex_colon());
        let _ = lifecycle.on_session_start(&client_id, None);

        let clipboard_task = if let Ok(acceptor) = session.clipboard_acceptor() {
            let host_origin_id =
                u64::from(std::process::id()).wrapping_mul(0x9E37_79B9) ^ 0x484F_5354;
            Some(tokio::spawn(async move {
                if let Ok(channel) = acceptor.accept().await {
                    run_clipboard_sync_loop(channel, host_origin_id).await;
                }
            }))
        } else {
            None
        };

        let (session_shutdown, revocation_watcher) = if let (Some(ref cfg_dir), Some(peer_fp)) =
            (&trust_store_dir, session.peer_fingerprint())
        {
            let (sess_stop_tx, sess_stop_rx) = watch::channel(false);
            let mut outer_shutdown = shutdown.clone();
            let watch_dir = cfg_dir.clone();
            let peer_hex = peer_fp.to_hex_colon();
            let watcher = tokio::spawn(async move {
                let Ok(dev_fp) = DeviceFingerprint::parse_hex(&peer_hex) else {
                    return;
                };
                let mut last_gen = crate::apps_cli::read_policy_generation(&watch_dir);
                let mut interval = tokio::time::interval(Duration::from_millis(20));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    tokio::select! {
                        () = wait_for_shutdown(&mut outer_shutdown) => {
                            let _ = sess_stop_tx.send(true);
                            break;
                        }
                        _ = interval.tick() => {
                            let current_gen = crate::apps_cli::read_policy_generation(&watch_dir);
                            if current_gen != last_gen {
                                last_gen = current_gen;
                                if crate::apps_cli::authorize_live_desktop_peer(
                                    &watch_dir,
                                    &dev_fp,
                                    FeatureFlags::VIDEO_H264,
                                )
                                .is_err()
                                {
                                    eprintln!("QUICKMOTE_HOST_EVENT revoked peer={}", sanitize_text(&peer_hex));
                                    let _ = sess_stop_tx.send(true);
                                    break;
                                }
                            }
                        }
                    }
                }
            });
            (Some(sess_stop_rx), Some(watcher))
        } else {
            (shutdown.clone(), None)
        };

        let run_params = HostStreamRunParams {
            video: active_video_params,
            max_frames: config.frames,
            warnings: active_warnings,
            quality_profile: config.quality_profile,
            initial_bitrate_kbps: active_initial_bitrate_kbps,
        };
        let report = match active_pipeline {
            HostPipelineChoice::DirectEncoded(mut direct_source) => {
                if config.frames == 0 {
                    let _ = direct_source.request_keyframe();
                }
                run_host_encoded_stream_with_input(
                    session,
                    direct_source,
                    run_params,
                    active_injector,
                    session_shutdown,
                )
                .await
            }
            HostPipelineChoice::RawAndEncoder { source, encoder } => {
                run_host_stream_with_input(
                    session,
                    source,
                    encoder,
                    run_params,
                    active_injector,
                    session_shutdown,
                )
                .await
            }
        };

        if let Some(watcher) = revocation_watcher {
            watcher.abort();
        }
        if let Some(task) = clipboard_task {
            task.abort();
        }
        let _ = lifecycle.on_client_cancelled();
        eprintln!("QUICKMOTE_HOST_EVENT disconnected");

        match report {
            Ok(rep) => {
                last_report = Some(rep);
                if !config.serve {
                    break;
                }
            }
            Err(err) => {
                if !config.serve {
                    shutdown_bg_apps_tasks(&bg_shutdown_tx, bg_apps_tasks, bg_shutdown_forwarder)
                        .await;
                    server.close();
                    return Err(err);
                }
            }
        }
    }

    shutdown_bg_apps_tasks(&bg_shutdown_tx, bg_apps_tasks, bg_shutdown_forwarder).await;
    server.close();
    Ok(last_report.unwrap_or(HostRunReport {
        schema_version: SCHEMA_VERSION,
        platform: current_platform_id().to_string(),
        protocol_version: ProtocolVersion::CURRENT.to_string(),
        codec: active_codec.as_str().to_string(),
        encoder_backend: video_params.encoder_backend.as_str().to_string(),
        hardware_accelerated: video_params.hardware_accelerated,
        width: video_params.width,
        height: video_params.height,
        target_fps: video_params.fps,
        frames_sent: 0,
        datagrams_sent: 0,
        keyframe_requests_handled: 0,
        rtt_ms: 0.0,
        input_control_negotiated: offer_input,
        input_backend: "serve-idle".to_string(),
        pointer_events_received: 0,
        input_events_received: 0,
        warnings: Vec::new(),
    }))
}

async fn shutdown_bg_apps_tasks(
    bg_shutdown_tx: &watch::Sender<bool>,
    bg_apps_tasks: Vec<tokio::task::JoinHandle<()>>,
    bg_shutdown_forwarder: Option<tokio::task::JoinHandle<()>>,
) {
    shutdown_bg_apps_tasks_with_timeout(
        bg_shutdown_tx,
        bg_apps_tasks,
        bg_shutdown_forwarder,
        BG_APPS_SHUTDOWN_TIMEOUT,
    )
    .await;
}

async fn shutdown_bg_apps_tasks_with_timeout(
    bg_shutdown_tx: &watch::Sender<bool>,
    bg_apps_tasks: Vec<tokio::task::JoinHandle<()>>,
    bg_shutdown_forwarder: Option<tokio::task::JoinHandle<()>>,
    timeout: Duration,
) {
    let _ = bg_shutdown_tx.send(true);
    if let Some(forwarder) = bg_shutdown_forwarder {
        forwarder.abort();
    }
    if bg_apps_tasks.is_empty() {
        return;
    }
    let deadline = tokio::time::Instant::now() + timeout;
    for mut handle in bg_apps_tasks {
        if handle.is_finished() {
            let _ = handle.await;
        } else if tokio::time::timeout_at(deadline, &mut handle)
            .await
            .is_err()
        {
            handle.abort();
            let _ = tokio::time::timeout(Duration::from_millis(200), handle).await;
        }
    }
}

fn resolve_host_identity_for_apps(trust_store_dir: Option<&Path>) -> (String, String) {
    let os_hostname = std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if let Some(dir) = trust_store_dir {
        if let Ok(Some(identity)) = load_existing_identity(dir) {
            let name = if identity.device_name.eq_ignore_ascii_case("quickmote-host")
                || identity.device_name.trim().is_empty()
            {
                os_hostname.unwrap_or(identity.device_name)
            } else {
                identity.device_name
            };
            return (identity.device_id, name);
        }
    }
    let host_name = os_hostname.unwrap_or_else(|| "local-host".to_string());
    ("local".to_string(), host_name)
}

/// Decides whether a discovered macOS application window candidate is settled enough to attach
/// `QuickmoteMacCapture` during `prepare_app_stream`.
///
/// - On-screen windows are accepted immediately.
/// - Already-existing titled windows on another macOS Space (e.g. Desktop 2) are accepted
///   immediately so off-Space Seamless Apps sessions incur zero startup delay.
/// - On cold launches (or apps previously running with zero real open windows), off-screen
///   candidates wait a brief settlement grace so transient AppKit `500x500` phantom windows or
///   unordered pre-mapped windows do not beat the app's real on-screen window.
#[must_use]
fn macos_window_candidate_ready(
    win: &MacOsAppWindowTarget,
    elapsed: Duration,
    had_usable_preexisting: bool,
) -> bool {
    if win.on_screen {
        return true;
    }
    if win.has_title {
        return had_usable_preexisting || elapsed >= MACOS_APP_COLD_OFFSCREEN_TITLED_GRACE;
    }
    elapsed >= MACOS_APP_COLD_OFFSCREEN_UNTITLED_GRACE
}

/// Returns `true` when a macOS single-window pipeline startup failure reflects a transient or
/// non-producing window (such as an unordered AppKit phantom window or a splash screen that closed
/// during startup) and `prepare_app_stream` should re-query `--find-window`.
#[must_use]
fn is_retryable_macos_app_window_error(err: &M2Error) -> bool {
    match err {
        M2Error::Capture(CaptureError::HeadlessNoVirtualOutput(_)) => true,
        M2Error::Capture(CaptureError::BackendUnavailable(detail)) => {
            detail.contains("ScreenCaptureKit")
        }
        _ => false,
    }
}

/// A failed app launch must never fall through to desktop capture or global input.
fn prepare_app_stream(
    mut config: HostCliConfig,
    entry: Option<quickmote_apps::catalog::AppEntry>,
    max_frames: Option<u64>,
    prefs: ClientStreamPreferences,
    shutdown: Option<watch::Receiver<bool>>,
) -> Result<PreparedHostPipeline, String> {
    if shutdown.as_ref().is_some_and(|rx| *rx.borrow()) {
        return Err("host shutting down".into());
    }
    if config.source == HostSourceChoice::Synthetic {
        if config.input != InputInjectorChoice::None {
            config.input = InputInjectorChoice::Fake;
        }
        return build_host_pipeline_for_session(&config, max_frames, prefs)
            .map_err(|err| err.to_string());
    }
    let entry = entry.ok_or("Application not found in host catalog")?;
    if cfg!(target_os = "linux") {
        return try_build_linux_isolated_app_pipeline(&config, &entry, max_frames, prefs).map_err(
            |failure| {
                let (reason, user_message) = match failure {
                    LinuxIsolationFailure::Infrastructure(reason) => (
                        reason,
                        "Could not start the isolated Linux app session. The desktop was not shared.",
                    ),
                    LinuxIsolationFailure::AppExecutableMissing(reason) => (
                        reason,
                        "The Linux app executable could not be found on the host. The desktop was not shared.",
                    ),
                    LinuxIsolationFailure::AppExitedDuringStartup(reason) => (
                        reason,
                        "The Linux app exited during startup in the isolated session. The desktop was not shared.",
                    ),
                };
                eprintln!(
                    "QUICKMOTE_HOST_EVENT apps_isolation_failed reason={}",
                    sanitize_text(&reason)
                );
                user_message.into()
            },
        );
    }
    if !cfg!(target_os = "macos") {
        return Err("Seamless Apps hosting is unavailable on this platform".into());
    }
    let query = if entry.app_id.starts_with("macos.bundle.") {
        &entry.name
    } else {
        &entry.app_id
    };
    // Fail-safe to `true` when app state cannot be queried so pre-existing user apps are never closed.
    let was_running_before_launch =
        check_macos_app_state(query, None).is_none_or(|state| state.running);
    let had_usable_preexisting =
        find_macos_app_window(query, None).is_some_and(|win| win.on_screen || win.has_title);

    crate::apps_cli::spawn_catalog_app_safely(&entry)?;
    config.source = HostSourceChoice::MacOs;

    let started = Instant::now();
    let deadline = started + MACOS_APP_LAUNCH_DEADLINE;
    let mut failed_offscreen_ids: Vec<u32> = Vec::new();
    let mut failed_onscreen_ids: Vec<u32> = Vec::new();
    let mut last_connect_error: Option<String> = None;

    loop {
        if shutdown.as_ref().is_some_and(|rx| *rx.borrow()) {
            return Err("host shutting down".into());
        }
        // First query without exclusions so a window ID that previously failed while off-screen
        // becomes immediately eligible again if the app subsequently orders it on-screen.
        let mut candidate = find_macos_app_window(query, None);
        if let Some(win) = candidate {
            let blocked = if win.on_screen {
                failed_onscreen_ids.contains(&win.window_id)
            } else {
                failed_offscreen_ids.contains(&win.window_id)
            };
            if blocked {
                let mut excluded = failed_offscreen_ids.clone();
                excluded.extend_from_slice(&failed_onscreen_ids);
                candidate = find_macos_app_window_with_exclusions(query, &excluded, None);
            }
        }

        if let Some(window) = candidate {
            if macos_window_candidate_ready(&window, started.elapsed(), had_usable_preexisting) {
                match build_host_pipeline_for_session_with_window(
                    &config,
                    max_frames,
                    prefs,
                    Some(window),
                ) {
                    Ok(mut prepared) => {
                        prepared.macos_app_close = Some(MacOsAppCloseContext {
                            owner_pid: window.owner_pid,
                            query: query.to_string(),
                            bundle_id: entry.app_id.clone(),
                            launched_by_session: !was_running_before_launch,
                        });
                        return Ok(prepared);
                    }
                    Err(err) if is_retryable_macos_app_window_error(&err) => {
                        last_connect_error = Some(err.to_string());
                        if window.on_screen {
                            if !failed_onscreen_ids.contains(&window.window_id) {
                                failed_onscreen_ids.push(window.window_id);
                            }
                        } else if !failed_offscreen_ids.contains(&window.window_id) {
                            failed_offscreen_ids.push(window.window_id);
                        }
                    }
                    Err(err) => return Err(err.to_string()),
                }
            }
        }

        if Instant::now() >= deadline {
            return Err(last_connect_error.unwrap_or_else(|| {
                "Could not locate the macOS app window. The desktop was not shared.".into()
            }));
        }
        std::thread::sleep(MACOS_APP_POLL_INTERVAL);
    }
}

enum LinuxIsolationFailure {
    Infrastructure(String),
    AppExecutableMissing(String),
    AppExitedDuringStartup(String),
}

fn try_build_linux_isolated_app_pipeline(
    config: &HostCliConfig,
    entry: &quickmote_apps::catalog::AppEntry,
    max_frames: Option<u64>,
    client_prefs: ClientStreamPreferences,
) -> Result<PreparedHostPipeline, LinuxIsolationFailure> {
    if !IsolatedKioskSession::is_available() {
        return Err(LinuxIsolationFailure::Infrastructure(
            "Missing Linux kiosk dependencies (Xvfb, weston, dbus-run-session, python3)"
                .to_string(),
        ));
    }
    let argv = crate::apps_cli::parse_desktop_exec_argv(&entry.launch_command);
    let Some((program, args)) = argv.split_first() else {
        return Err(LinuxIsolationFailure::AppExecutableMissing(format!(
            "application `{}` has an empty Linux Exec entry",
            sanitize_text(&entry.app_id)
        )));
    };

    let raw_w = if client_prefs.preferred_width >= 640 {
        client_prefs
            .preferred_width
            .clamp(640, quickmote_capture::linux_isolated::MAX_KIOSK_VIEWPORT.0)
    } else {
        1280
    };
    let raw_h = if client_prefs.preferred_height >= 480 {
        client_prefs
            .preferred_height
            .clamp(480, quickmote_capture::linux_isolated::MAX_KIOSK_VIEWPORT.1)
    } else {
        800
    };
    let kiosk_w = (raw_w & !1).max(64);
    let kiosk_h = (raw_h & !1).max(64);

    let mut kiosk = IsolatedKioskSession::start_with_client_cursor(
        kiosk_w,
        kiosk_h,
        config.cursor == CursorModeChoice::Local,
    )
    .map_err(|e| LinuxIsolationFailure::Infrastructure(e.to_string()))?;
    kiosk.spawn_app(program, args).map_err(|e| {
        let msg = e.to_string();
        if msg.contains("isolated app executable is unavailable") {
            LinuxIsolationFailure::AppExecutableMissing(msg)
        } else {
            LinuxIsolationFailure::Infrastructure(msg)
        }
    })?;

    let encoder_preference = match config.encoder {
        EncoderChoice::Auto => DirectEncoderPreference::Auto,
        EncoderChoice::Nvenc => DirectEncoderPreference::Nvenc,
        EncoderChoice::VaApi => DirectEncoderPreference::VaApi,
        EncoderChoice::X264 => DirectEncoderPreference::X264,
        EncoderChoice::VideoToolbox | EncoderChoice::Fake => DirectEncoderPreference::Auto,
    };
    let initial_bitrate_kbps =
        effective_host_bitrate_kbps(config, kiosk_w, kiosk_h, config.fps, Codec::Hevc);
    let gop_size = direct_encoded_gop_size(config.fps, max_frames.is_some());

    let injector: Box<dyn InputInjector> = match config.input {
        InputInjectorChoice::None => Box::new(NoopInputInjector::new()),
        InputInjectorChoice::Fake => Box::new(FakeInputInjector::new()),
        _ => Box::new(
            X11XTestInjector::connect(X11XTestConfig::new(
                kiosk.x11_display().to_string(),
                kiosk_w,
                kiosk_h,
            ))
            .map_err(|e| LinuxIsolationFailure::Infrastructure(e.to_string()))?
            .with_viewport(kiosk.viewport())
            .with_display_guard(kiosk.display_guard()),
        ),
    };

    let kiosk_cfg = IsolatedKioskConfig {
        width: kiosk_w,
        height: kiosk_h,
        fps: config.fps,
        encoder_preference,
        bitrate_kbps: initial_bitrate_kbps,
        gop_size,
        // Weston already composites the Wayland cursor in embedded mode.
        // Never add the outer X11 pointer on top of it.
        show_cursor: false,
        max_frames,
        start_timeout_secs: 15,
    };

    let source = X11EncodedCaptureSource::connect_with_kiosk(kiosk_cfg, kiosk).map_err(|e| {
        let msg = e.to_string();
        if msg.contains("isolated app exited during startup") {
            LinuxIsolationFailure::AppExitedDuringStartup(msg)
        } else {
            LinuxIsolationFailure::Infrastructure(msg)
        }
    })?;
    let kind = source.encoder_kind();
    let backend = direct_encoder_backend_kind(kind);
    let actual_info = source.info();
    let active_codec = match source.codec() {
        DirectVideoCodec::H264 => Codec::H264,
        DirectVideoCodec::Hevc => Codec::Hevc,
    };
    let video_params = VideoStreamParams {
        width: actual_info.width,
        height: actual_info.height,
        fps: actual_info.fps.max(1),
        encoder_backend: backend,
        hardware_accelerated: kind.is_hardware(),
    };
    let host_offer = build_host_offer_for_config(config, false, active_codec);
    let direct_bitrate = source.initial_bitrate_kbps().or(Some(initial_bitrate_kbps));

    Ok(PreparedHostPipeline {
        pipeline: HostPipelineChoice::DirectEncoded(Box::new(source)),
        injector,
        video_params,
        host_offer,
        pipeline_label: format!("isolated-kiosk:{}", kind.as_str()),
        offer_touchpad: false,
        active_codec,
        initial_bitrate_kbps: direct_bitrate,
        warnings: Vec::new(),
        macos_app_close: None,
    })
}

async fn send_apps_host_error(session: &mut HostVideoSession, msg: &str) {
    let clean = sanitize_text(msg);
    let _ = session
        .send_apps_envelope(vec![TlvField {
            tag: crate::apps_cli::TLV_APPS_RESP_ERROR,
            flags: 0,
            value: clean.as_bytes().to_vec(),
        }])
        .await;
    let _ = session.send_session_end(clean).await;
    let _ = tokio::time::timeout(Duration::from_millis(500), session.connection().closed()).await;
}

async fn handle_live_apps_host_session(
    mut session: HostVideoSession,
    ctx: AppsHostSessionContext,
    config: &HostCliConfig,
    trust_store_dir: Option<&Path>,
    max_frames: Option<u64>,
    active_macos_apps: MacOsAppSessionRegistry,
    shutdown: &mut Option<watch::Receiver<bool>>,
) {
    let incoming_tlvs = {
        let mut received = None;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            let event = tokio::select! {
                res = tokio::time::timeout(remaining, session.handle_control_once()) => res,
                () = wait_for_shutdown(shutdown) => break,
            };
            match event {
                Ok(Ok(HostControlEvent::PingReplied { .. })) => continue,
                Ok(Ok(HostControlEvent::Other(ControlMessage::AppsEnvelope { tlvs, .. }))) => {
                    received = Some(tlvs);
                    break;
                }
                Ok(Ok(HostControlEvent::SessionEnded { .. })) | Ok(Ok(_)) | Ok(Err(_)) | Err(_) => {
                    break
                }
            }
        }
        received
    };

    let Some(tlvs) = incoming_tlvs else {
        return;
    };
    let Some(first_tlv) = tlvs.first() else {
        send_apps_host_error(&mut session, "empty Seamless Apps request envelope").await;
        return;
    };

    let (host_device_id, host_name) = resolve_host_identity_for_apps(trust_store_dir);
    let matrix = crate::apps_cli::detect_host_capability_matrix();

    match first_tlv.tag {
        crate::apps_cli::TLV_APPS_REQ_CATALOG => {
            let peer_policy = if let (Some(dir), Some(fp)) = (trust_store_dir, ctx.peer_fp.as_ref())
            {
                match crate::apps_cli::authorize_live_apps_peer(dir, fp, FeatureFlags::APPS_SESSION)
                {
                    Ok((_feats, _dev_id, policy)) => policy,
                    Err(reason) => {
                        send_apps_host_error(&mut session, &reason).await;
                        eprintln!("QUICKMOTE_HOST_EVENT apps_served kind=catalog_denied");
                        return;
                    }
                }
            } else {
                None
            };

            let search = std::str::from_utf8(&first_tlv.value)
                .ok()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);

            let catalog = crate::apps_cli::scan_local_app_catalog(&host_device_id);
            let query = CatalogQuery {
                search,
                ..CatalogQuery::default()
            };
            let mut entries = catalog.query(&query);
            if let Some(ref policy) = peer_policy {
                if policy.preset == PermissionPreset::SelectedApps
                    || !policy.allowed_app_ids.is_empty()
                {
                    entries.retain(|entry| {
                        policy
                            .allowed_app_ids
                            .iter()
                            .any(|allowed| allowed == &entry.app_id)
                    });
                }
            }

            let payload = crate::apps_cli::render_catalog_json(&entries, &host_name, &matrix);
            match session
                .open_prefixed_uni_stream(StreamPreamble::CatalogLowPriority)
                .await
            {
                Ok(mut send) => {
                    if send.write_all(payload.as_bytes()).await.is_ok() {
                        let _ = send.finish();
                    }
                }
                Err(_) => return,
            }
            let _ = session.send_session_end("catalog delivered").await;
            let _ = tokio::time::timeout(Duration::from_millis(500), session.connection().closed())
                .await;
            eprintln!("QUICKMOTE_HOST_EVENT apps_served kind=catalog");
        }
        crate::apps_cli::TLV_APPS_REQ_WINDOWS => {
            if let (Some(dir), Some(fp)) = (trust_store_dir, ctx.peer_fp.as_ref()) {
                if let Err(reason) =
                    crate::apps_cli::authorize_live_apps_peer(dir, fp, FeatureFlags::APPS_SESSION)
                {
                    send_apps_host_error(&mut session, &reason).await;
                    eprintln!("QUICKMOTE_HOST_EVENT apps_served kind=windows_denied");
                    return;
                }
            }

            let payload = crate::apps_cli::render_windows_json(&host_device_id, &matrix);
            match session
                .open_prefixed_uni_stream(StreamPreamble::CatalogLowPriority)
                .await
            {
                Ok(mut send) => {
                    if send.write_all(payload.as_bytes()).await.is_ok() {
                        let _ = send.finish();
                    }
                }
                Err(_) => return,
            }
            let _ = session.send_session_end("windows delivered").await;
            let _ = tokio::time::timeout(Duration::from_millis(500), session.connection().closed())
                .await;
            eprintln!("QUICKMOTE_HOST_EVENT apps_served kind=windows");
        }
        crate::apps_cli::TLV_APPS_REQ_LAUNCH => {
            let Ok(req_str) = std::str::from_utf8(&first_tlv.value) else {
                send_apps_host_error(&mut session, "launch request payload is not valid UTF-8")
                    .await;
                return;
            };
            let Ok(req_json) = parse_json(req_str) else {
                send_apps_host_error(&mut session, "launch request payload is not valid JSON")
                    .await;
                return;
            };
            let Some(app_id) = req_json
                .get("app_id")
                .and_then(JsonValue::as_str)
                .map(ToString::to_string)
            else {
                send_apps_host_error(&mut session, "launch request is missing `app_id`").await;
                return;
            };
            let project_id = req_json
                .get("project_id")
                .and_then(JsonValue::as_str)
                .map(ToString::to_string);
            let policy_label = req_json
                .get("policy")
                .and_then(JsonValue::as_str)
                .unwrap_or("reuse-or-launch")
                .to_string();
            let stream_requested = req_json
                .get("stream")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false);

            if let Err(err) =
                crate::apps_cli::validate_launch_arguments(&app_id, project_id.as_deref())
            {
                send_apps_host_error(&mut session, &err.to_string()).await;
                eprintln!("QUICKMOTE_HOST_EVENT apps_served kind=launch_denied");
                return;
            }

            if let (Some(dir), Some(fp)) = (trust_store_dir, ctx.peer_fp.as_ref()) {
                if let Err(reason) = crate::apps_cli::authorize_live_apps_launch_on_host(
                    dir,
                    fp,
                    &app_id,
                    project_id.as_deref(),
                    &matrix,
                ) {
                    send_apps_host_error(&mut session, &reason).await;
                    eprintln!("QUICKMOTE_HOST_EVENT apps_served kind=launch_denied");
                    return;
                }
            }

            let catalog = crate::apps_cli::scan_local_app_catalog(&host_device_id);
            let found_entry = catalog
                .query(&CatalogQuery::default())
                .into_iter()
                .find(|entry| entry.app_id == app_id)
                .cloned();
            if found_entry.is_none() && config.source != HostSourceChoice::Synthetic {
                send_apps_host_error(
                    &mut session,
                    &format!(
                        "application `{}` was not found in host catalog",
                        sanitize_text(&app_id)
                    ),
                )
                .await;
                eprintln!("QUICKMOTE_HOST_EVENT apps_served kind=launch_denied");
                return;
            }

            if !stream_requested {
                let ack = crate::apps_cli::render_launch_ack_json(
                    &app_id,
                    &host_device_id,
                    &host_name,
                    &policy_label,
                    project_id.as_deref(),
                    false,
                    None,
                );
                match session
                    .open_prefixed_uni_stream(StreamPreamble::AppsControl)
                    .await
                {
                    Ok(mut send) => {
                        if send.write_all(ack.as_bytes()).await.is_ok() {
                            let _ = send.finish();
                        }
                    }
                    Err(_) => return,
                }
                let _ = session.send_session_end("launch resolved").await;
                let _ =
                    tokio::time::timeout(Duration::from_millis(500), session.connection().closed())
                        .await;
                eprintln!(
                    "QUICKMOTE_HOST_EVENT apps_served kind=launch app_id={} streaming=false",
                    sanitize_text(&app_id)
                );
                return;
            }

            let mut app_config = config.clone();
            app_config.cursor = if cfg!(target_os = "linux") && !session.client_cursor_enabled() {
                CursorModeChoice::Embedded
            } else {
                CursorModeChoice::Local
            };
            let prepare_shutdown = shutdown.clone();
            let prepared = match tokio::task::spawn_blocking(move || {
                prepare_app_stream(
                    app_config,
                    found_entry,
                    max_frames,
                    ctx.client_prefs,
                    prepare_shutdown,
                )
            })
            .await
            {
                Ok(Ok(prepared)) => {
                    if shutdown.as_ref().is_some_and(|rx| *rx.borrow()) {
                        drop(prepared);
                        return;
                    }
                    prepared
                }
                Ok(Err(reason)) => {
                    send_apps_host_error(&mut session, &reason).await;
                    eprintln!("QUICKMOTE_HOST_EVENT apps_served kind=launch_failed");
                    return;
                }
                Err(_) => {
                    send_apps_host_error(&mut session, "Seamless Apps setup failed").await;
                    return;
                }
            };

            let ack = crate::apps_cli::render_launch_ack_json(
                &app_id,
                &host_device_id,
                &host_name,
                &policy_label,
                project_id.as_deref(),
                session.input_enabled()
                    && matches!(&prepared.pipeline,
                    HostPipelineChoice::DirectEncoded(source)
                    if source.info().kind == CaptureSourceKind::LinuxIsolatedKiosk
                        || source.resize_trigger().is_some()),
                Some((
                    prepared.video_params.width,
                    prepared.video_params.height,
                    prepared.video_params.fps,
                    prepared.active_codec,
                )),
            );
            match session
                .open_prefixed_uni_stream(StreamPreamble::AppsControl)
                .await
            {
                Ok(mut send) => {
                    if send.write_all(ack.as_bytes()).await.is_ok() {
                        let _ = send.finish();
                    }
                }
                Err(_) => return,
            }
            eprintln!(
                "QUICKMOTE_HOST_EVENT apps_served kind=launch app_id={} streaming=true",
                sanitize_text(&app_id)
            );

            let (session_shutdown, revocation_watcher) =
                if let (Some(cfg_dir), Some(peer_fp)) = (trust_store_dir, ctx.peer_fp) {
                    let (sess_stop_tx, sess_stop_rx) = watch::channel(false);
                    let mut outer_shutdown = shutdown.clone();
                    let watch_dir = cfg_dir.to_path_buf();
                    let watch_app_id = app_id.clone();
                    let watch_project_id = project_id.clone();
                    let watch_matrix = matrix.clone();
                    let peer_hex = peer_fp.to_hex_colon();
                    let watcher = tokio::spawn(async move {
                        let mut last_gen = crate::apps_cli::read_policy_generation(&watch_dir);
                        let mut interval = tokio::time::interval(Duration::from_millis(20));
                        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                        loop {
                            tokio::select! {
                                () = wait_for_shutdown(&mut outer_shutdown) => {
                                    let _ = sess_stop_tx.send(true);
                                    break;
                                }
                                _ = interval.tick() => {
                                    let current_gen =
                                        crate::apps_cli::read_policy_generation(&watch_dir);
                                    if current_gen != last_gen {
                                        last_gen = current_gen;
                                        if crate::apps_cli::authorize_live_apps_launch_on_host(
                                            &watch_dir,
                                            &peer_fp,
                                            &watch_app_id,
                                            watch_project_id.as_deref(),
                                            &watch_matrix,
                                        )
                                        .is_err()
                                        {
                                            eprintln!(
                                                "QUICKMOTE_HOST_EVENT revoked peer={}",
                                                sanitize_text(&peer_hex)
                                            );
                                            let _ = sess_stop_tx.send(true);
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    });
                    (Some(sess_stop_rx), Some(watcher))
                } else {
                    (shutdown.clone(), None)
                };

            let PreparedHostPipeline {
                pipeline: active_pipeline,
                injector: active_injector,
                video_params: active_video_params,
                active_codec: stream_codec,
                initial_bitrate_kbps: active_initial_bitrate_kbps,
                warnings: active_warnings,
                macos_app_close,
                ..
            } = prepared;

            if let Some(ref close_ctx) = macos_app_close {
                active_macos_apps.register(close_ctx.owner_pid);
            }
            let close_app_requested = Arc::new(AtomicBool::new(false));

            let run_params = HostStreamRunParams {
                video: active_video_params,
                max_frames: config.frames,
                warnings: active_warnings,
                quality_profile: config.quality_profile,
                initial_bitrate_kbps: active_initial_bitrate_kbps,
            };

            let _ = match active_pipeline {
                HostPipelineChoice::DirectEncoded(mut direct_source) => {
                    if config.frames == 0 {
                        let _ = direct_source.request_keyframe();
                    }
                    run_host_encoded_stream_with_input_codec(
                        session,
                        direct_source,
                        run_params,
                        active_injector,
                        Some(stream_codec),
                        Some(Arc::clone(&close_app_requested)),
                        session_shutdown,
                    )
                    .await
                }
                HostPipelineChoice::RawAndEncoder { source, encoder } => {
                    run_host_stream_with_input_codec(
                        session,
                        source,
                        encoder,
                        run_params,
                        active_injector,
                        Some(stream_codec),
                        Some(Arc::clone(&close_app_requested)),
                        session_shutdown,
                    )
                    .await
                }
            };

            if let Some(watcher) = revocation_watcher {
                watcher.abort();
            }

            if let Some(close_ctx) = macos_app_close {
                let remaining = active_macos_apps.unregister_and_remaining(close_ctx.owner_pid);
                let explicit_close = close_app_requested.load(Ordering::Acquire);
                if explicit_close && close_ctx.launched_by_session && remaining == 0 {
                    let query = close_ctx.query.clone();
                    let live_window_count = tokio::task::spawn_blocking(move || {
                        check_macos_app_state(&query, None).map_or(0, |state| state.window_count)
                    })
                    .await
                    .unwrap_or(0);
                    if should_terminate_macos_app_on_close(
                        explicit_close,
                        close_ctx.launched_by_session,
                        remaining,
                        live_window_count,
                        &close_ctx.bundle_id,
                    ) {
                        let pid = close_ctx.owner_pid;
                        let terminated = tokio::task::spawn_blocking(move || {
                            terminate_macos_app_gracefully(pid, None)
                        })
                        .await
                        .unwrap_or(false);
                        eprintln!(
                            "QUICKMOTE_HOST_EVENT apps_closed app_id={} terminated={terminated}",
                            sanitize_text(&close_ctx.bundle_id)
                        );
                    }
                }
            }
            eprintln!("QUICKMOTE_HOST_EVENT disconnected");
        }
        other => {
            send_apps_host_error(
                &mut session,
                &format!("unsupported Seamless Apps request TLV tag 0x{other:04x}"),
            )
            .await;
            eprintln!("QUICKMOTE_HOST_EVENT apps_served kind=unsupported");
        }
    }
}

/// Safe, non-destructive [`HostStateBackend`] for live host sessions that snapshots the active
/// stream dimensions and guarantees open applications and user sign-in are always preserved.
struct SafeLiveHostStateBackend {
    width: u32,
    height: u32,
    fps: u32,
}

impl SafeLiveHostStateBackend {
    const fn new(width: u32, height: u32, fps: u32) -> Self {
        Self { width, height, fps }
    }
}

impl HostStateBackend for SafeLiveHostStateBackend {
    fn capture_pre_session_state(&self) -> Result<PreSessionState, MvpError> {
        let lock_state = crate::apps_cli::detect_live_host_lock_state();
        let was_locked = matches!(
            lock_state,
            HostLockState::LockedDesktop
                | HostLockState::NoSession
                | HostLockState::PrebootUnavailable
        );
        Ok(PreSessionState {
            was_locked,
            display_layout: DisplayLayoutSnapshot {
                displays: vec![DisplayMode {
                    display_id: "active-display".to_string(),
                    width: self.width,
                    height: self.height,
                    scale_percent: 100,
                    refresh_hz: self.fps,
                    primary: true,
                }],
            },
            preserve_open_apps: true,
            keep_user_signed_in: true,
        })
    }

    fn apply_session_display_layout(
        &mut self,
        _layout: &DisplayLayoutSnapshot,
    ) -> Result<(), MvpError> {
        Ok(())
    }

    fn restore_display_layout(&mut self, _layout: &DisplayLayoutSnapshot) -> Result<(), MvpError> {
        Ok(())
    }

    fn lock_screen(&mut self) -> Result<(), MvpError> {
        Ok(())
    }
}

/// Runs a bidirectional [`ClipboardSyncEngine`] loop over a live QUIC [`ClipboardChannel`].
pub(crate) async fn run_clipboard_sync_loop(mut channel: ClipboardChannel, local_origin_id: u64) {
    let (sender, receiver) = channel.split();
    let engine = Arc::new(Mutex::new(ClipboardSyncEngine::new(
        SystemClipboardBackend,
        local_origin_id,
        true,
    )));
    let mut poll_interval = tokio::time::interval(Duration::from_millis(250));
    loop {
        tokio::select! {
            incoming = receiver.recv_message() => {
                match incoming {
                    Ok(ClipboardMessage::TextUpdate { seq, origin_id, text }) => {
                        let eng = Arc::clone(&engine);
                        let _ = tokio::task::spawn_blocking(move || {
                            if let Ok(mut guard) = eng.lock() {
                                let _ = guard.apply_remote_update(seq, origin_id, &text);
                            }
                        })
                        .await;
                    }
                    Err(_) => break,
                }
            }
            _ = poll_interval.tick() => {
                let eng = Arc::clone(&engine);
                let outbound = tokio::task::spawn_blocking(move || {
                    eng.lock()
                        .ok()
                        .and_then(|mut guard| guard.poll_local_change().ok().flatten())
                })
                .await
                .ok()
                .flatten();
                if let Some(update) = outbound {
                    if sender
                        .send_text_update(update.seq, update.origin_id, update.text)
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
    }
}

/// Executes the `quickmote-cli client` CLI workflow: connects to the configured QUIC host,
/// initializes the selected decoder and presentation sink (`headless` or `macos-window`),
/// wires M3 remote input forwarding when negotiated, streams and renders video frames, and
/// returns an [`M2SessionReport`].
///
/// # Errors
///
/// Returns [`M2Error`] if address policy validation, TLS pinning, QUIC handshake, decoder setup,
/// or viewer sink initialization/presentation fails.
pub async fn run_client_cli(
    config: &ClientCliConfig,
    shutdown: Option<watch::Receiver<bool>>,
) -> Result<M2SessionReport, M2Error> {
    let network_policy = if config.allow_loopback {
        NetworkPolicy::TailscaleOrLoopback
    } else {
        NetworkPolicy::TailscaleOnly
    };
    let trust_policy = match config.fingerprint {
        Some(fp) => TrustPolicy::PinnedFingerprint(fp),
        None => TrustPolicy::PrototypeTrustOnFirstUse,
    };

    let timeouts = TransportTimeouts::with_idle_timeout_secs(config.idle_timeout_secs);
    let session = ClientVideoSession::connect_with_timeouts(
        config.connect,
        ClientConnectConfig {
            offer: negotiation_offer(config.enable_input),
            preferred_width: config.preferred_width,
            preferred_height: config.preferred_height,
            preferred_fps: 60,
            network_policy,
            trust_policy,
            reassembler: FrameReassemblerConfig::low_latency(),
        },
        timeouts,
    )
    .await?;

    run_connected_client_session(session, config, None, "client", None, shutdown).await
}

/// Runs an already-connected [`ClientVideoSession`] using the full native viewer presentation
/// pipeline, hardware VideoToolbox passthrough (when enabled on macOS), and bidirectional
/// [`ClientInputBridge`] forwarding (pointer datagrams, clicks, scroll, keyboard, and touchpad
/// gestures). Shared by both `client` and `connect`.
pub(crate) async fn run_connected_client_session(
    session: ClientVideoSession,
    config: &ClientCliConfig,
    window_title: Option<&str>,
    mode: &str,
    clipboard: Option<crate::viewer_clipboard::ViewerClipboard>,
    shutdown: Option<watch::Receiver<bool>>,
) -> Result<M2SessionReport, M2Error> {
    run_connected_client_session_with_video(
        session,
        config,
        window_title,
        mode,
        None,
        None,
        None,
        false,
        clipboard,
        shutdown,
    )
    .await
}

/// Runs a connected client session with optional video dimension, FPS, and codec overrides
/// (used by Seamless Apps launch streams where the host builds its encoder after `Welcome`).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_connected_client_session_with_video(
    mut session: ClientVideoSession,
    config: &ClientCliConfig,
    window_title: Option<&str>,
    mode: &str,
    override_dimensions: Option<VideoDimensions>,
    override_fps: Option<u32>,
    override_codec: Option<Codec>,
    app_resize: bool,
    clipboard: Option<crate::viewer_clipboard::ViewerClipboard>,
    shutdown: Option<watch::Receiver<bool>>,
) -> Result<M2SessionReport, M2Error> {
    let input_active = config.enable_input && session.input_enabled();
    let app_resize = app_resize
        && input_active
        && session
            .negotiated()
            .active_features
            .contains(FeatureFlags::APPS_SESSION);

    let effective_codec = override_codec.unwrap_or(session.negotiated().codec);
    let override_video_params = if override_dimensions.is_some() || override_fps.is_some() {
        let mut vp = session.video_params().clone();
        if let Some(dims) = override_dimensions {
            vp.width = dims.width;
            vp.height = dims.height;
        }
        if let Some(fps) = override_fps.filter(|&f| f > 0) {
            vp.fps = fps;
        }
        Some(vp)
    } else {
        None
    };

    let linux_gst_available = cfg!(target_os = "linux")
        && crate::sink::is_linux_gst_decoder_available_for_codec(effective_codec);
    if should_use_encoded_passthrough(
        config.render,
        config.decoder,
        cfg!(target_os = "macos"),
        linux_gst_available,
    ) {
        let (sink, input_bridge, passthrough_backend): (
            Box<dyn FrameSink>,
            Option<ClientInputBridge>,
            DecoderBackendKind,
        ) = match config.render {
            RenderSinkChoice::StdioPipe => {
                let (pipe_sink, bridge) =
                    spawn_stdio_pipe_with_input(config, &mut session, input_active, app_resize)?;
                (
                    Box::new(pipe_sink),
                    bridge,
                    DecoderBackendKind::VideoToolbox,
                )
            }
            RenderSinkChoice::LinuxWindow => {
                let (linux_sink, bridge) = spawn_linux_window_with_input(
                    config,
                    window_title,
                    &mut session,
                    input_active,
                    app_resize,
                    clipboard,
                )?;
                let hw_decoders =
                    crate::sink::probe_linux_gst_hw_decoders_for_codec(effective_codec);
                let backend = select_linux_passthrough_decoder_backend(&hw_decoders);
                (Box::new(linux_sink), bridge, backend)
            }
            _ => {
                let (mac_sink, bridge) = spawn_macos_window_with_input(
                    config,
                    window_title,
                    &mut session,
                    input_active,
                    app_resize,
                )?;
                (Box::new(mac_sink), bridge, DecoderBackendKind::VideoToolbox)
            }
        };
        let dimensions = match override_dimensions {
            Some(dims) => dims,
            None => {
                VideoDimensions::new(session.video_params().width, session.video_params().height)?
            }
        };
        return run_client_stream_inner(
            session,
            ClientDecodeStage::EncodedPassthrough {
                backend: passthrough_backend,
                dimensions,
            },
            sink,
            ClientStreamOptions {
                mode,
                max_frames: config.max_frames,
                warnings: Vec::new(),
                shutdown,
                input_bridge,
                override_codec: Some(effective_codec),
                override_video_params,
            },
        )
        .await;
    }

    let dims = match override_dimensions {
        Some(dims) => dims,
        None => VideoDimensions::new(session.video_params().width, session.video_params().height)?,
    };
    let decoder = build_decoder_with_format_and_codec(
        config.decoder,
        dims,
        PixelFormat::Bgra8,
        effective_codec,
    )?;
    let (sink, input_bridge): (Box<dyn FrameSink>, Option<ClientInputBridge>) = match config.render
    {
        RenderSinkChoice::Headless => (Box::new(HeadlessBenchSink::new()), None),
        RenderSinkChoice::MacOsWindow => {
            let (mac_sink, bridge) = spawn_macos_window_with_input(
                config,
                window_title,
                &mut session,
                input_active,
                app_resize,
            )?;
            (Box::new(mac_sink), bridge)
        }
        RenderSinkChoice::LinuxWindow => {
            let (linux_sink, bridge) = spawn_linux_window_with_input(
                config,
                window_title,
                &mut session,
                input_active,
                app_resize,
                clipboard,
            )?;
            (Box::new(linux_sink), bridge)
        }
        RenderSinkChoice::StdioPipe => {
            let (pipe_sink, bridge) =
                spawn_stdio_pipe_with_input(config, &mut session, input_active, app_resize)?;
            (Box::new(pipe_sink), bridge)
        }
    };

    run_client_stream_inner(
        session,
        ClientDecodeStage::Decode(decoder),
        sink,
        ClientStreamOptions {
            mode,
            max_frames: config.max_frames,
            warnings: Vec::new(),
            shutdown,
            input_bridge,
            override_codec: Some(effective_codec),
            override_video_params,
        },
    )
    .await
}

const CLICK_TARGET_BOX_SIZE: u32 = 160;
const CLICK_DETECT_ROI_SIZE: u32 = 120;
const CLICK_DARK_BGRA: [u8; 4] = [0x10, 0x10, 0x10, 0xFF];
const CLICK_GREEN_BGRA: [u8; 4] = [0x10, 0xF0, 0x10, 0xFF];
const CLICK_BG_BGRA: [u8; 4] = [0x24, 0x28, 0x30, 0xFF];
const CLICK_BAR_BGRA: [u8; 4] = [0xD0, 0x90, 0x30, 0xFF];

/// Synthetic [`FrameSource`] whose centered `160x160` target box flips immediately between
/// `#101010` and `#10F010` whenever an atomic toggle counter increments.
///
/// Used by [`run_click_latency_bench`] to measure real single-clock click-to-display latency
/// through the full Quickmote QUIC input -> host -> H.264 encode -> QUIC video -> decode pipeline.
#[derive(Debug)]
pub struct ReactiveClickFrameSource {
    width: u32,
    height: u32,
    fps: u32,
    pace_realtime: bool,
    toggle_counter: Arc<AtomicU64>,
    info: CaptureSourceInfo,
    dark_template: Vec<u8>,
    green_template: Vec<u8>,
    bar_max_x: usize,
    sequence: u64,
    stopped: bool,
    started_at: Instant,
    pacing_origin: Option<Instant>,
}

impl ReactiveClickFrameSource {
    /// Creates a new [`ReactiveClickFrameSource`] rendering `width x height` frames in the
    /// requested `pixel_format` (`Bgra8` or `Nv12`) at `fps`.
    ///
    /// Using `Nv12` on even dimensions reduces per-frame template copy and encoder upload
    /// bandwidth by 2.67x (11.06 MiB vs 29.49 MiB at `5120x1440`).
    ///
    /// # Errors
    ///
    /// Returns [`CaptureError::InvalidConfig`] if dimensions or `fps` are zero, unsupported for
    /// `pixel_format`, or overflow buffer size calculations.
    pub fn with_pixel_format(
        width: u32,
        height: u32,
        fps: u32,
        pixel_format: CapturePixelFormat,
        pace_realtime: bool,
        toggle_counter: Arc<AtomicU64>,
    ) -> Result<Self, CaptureError> {
        if width == 0 || height == 0 {
            return Err(CaptureError::InvalidConfig(format!(
                "reactive click frame dimensions must be non-zero, got {width}x{height}"
            )));
        }
        if fps == 0 {
            return Err(CaptureError::InvalidConfig(
                "reactive click frame rate must be greater than zero".to_string(),
            ));
        }
        let frame_len = pixel_format.bytes_per_frame(width, height).ok_or_else(|| {
            CaptureError::InvalidConfig(format!(
                "reactive click dimensions {width}x{height} incompatible with {pixel_format}"
            ))
        })?;

        let box_w = CLICK_TARGET_BOX_SIZE.min(width);
        let box_h = CLICK_TARGET_BOX_SIZE.min(height);
        let box_x = ((width - box_w) / 2) as usize;
        let box_y = ((height - box_h) / 2) as usize;

        let (dark_template, green_template) = match pixel_format {
            CapturePixelFormat::Bgra8 => (
                build_click_template(
                    frame_len,
                    width as usize,
                    height as usize,
                    (box_x, box_y, box_w as usize, box_h as usize),
                    CLICK_DARK_BGRA,
                ),
                build_click_template(
                    frame_len,
                    width as usize,
                    height as usize,
                    (box_x, box_y, box_w as usize, box_h as usize),
                    CLICK_GREEN_BGRA,
                ),
            ),
            CapturePixelFormat::Nv12 => (
                build_click_template_nv12(
                    frame_len,
                    width as usize,
                    height as usize,
                    (box_x, box_y, box_w as usize, box_h as usize),
                    (28, 128, 128),
                ),
                build_click_template_nv12(
                    frame_len,
                    width as usize,
                    height as usize,
                    (box_x, box_y, box_w as usize, box_h as usize),
                    (173, 42, 26),
                ),
            ),
            CapturePixelFormat::Rgb24 => {
                return Err(CaptureError::InvalidConfig(
                    "reactive click source supports Bgra8 and Nv12 pixel formats only".to_string(),
                ));
            }
        };

        let bar_max_x = box_x.saturating_sub(8).min(96);
        let info = CaptureSourceInfo {
            kind: CaptureSourceKind::Synthetic,
            width,
            height,
            fps,
            pixel_format,
            display_id: "reactive-click-0".to_string(),
            used_restore_token: false,
            display_picker_shown: false,
        };

        Ok(Self {
            width,
            height,
            fps,
            pace_realtime,
            toggle_counter,
            info,
            dark_template,
            green_template,
            bar_max_x,
            sequence: 0,
            stopped: false,
            started_at: Instant::now(),
            pacing_origin: None,
        })
    }

    /// Creates a new [`ReactiveClickFrameSource`] rendering `width x height` BGRA8 frames at `fps`.
    ///
    /// # Errors
    ///
    /// Returns [`CaptureError::InvalidConfig`] if dimensions or `fps` are zero or overflow buffer
    /// size calculations.
    pub fn new(
        width: u32,
        height: u32,
        fps: u32,
        pace_realtime: bool,
        toggle_counter: Arc<AtomicU64>,
    ) -> Result<Self, CaptureError> {
        Self::with_pixel_format(
            width,
            height,
            fps,
            CapturePixelFormat::Bgra8,
            pace_realtime,
            toggle_counter,
        )
    }

    fn elapsed_us(&self) -> u64 {
        u64::try_from(self.started_at.elapsed().as_micros()).unwrap_or(u64::MAX)
    }
}

fn build_click_template(
    frame_len: usize,
    width: usize,
    height: usize,
    box_rect: (usize, usize, usize, usize),
    box_color: [u8; 4],
) -> Vec<u8> {
    let (box_x, box_y, box_w, box_h) = box_rect;
    let mut bg_row = vec![0u8; width * 4];
    for px in bg_row.as_chunks_mut::<4>().0 {
        *px = CLICK_BG_BGRA;
    }

    let mut box_row = bg_row.clone();
    let box_start = box_x * 4;
    let box_end = (box_x + box_w) * 4;
    for px in box_row[box_start..box_end].as_chunks_mut::<4>().0 {
        *px = box_color;
    }

    let mut frame = vec![0u8; frame_len];
    let row_bytes = width * 4;
    for y in 0..height {
        let dst = &mut frame[y * row_bytes..(y + 1) * row_bytes];
        if y >= box_y && y < box_y + box_h {
            dst.copy_from_slice(&box_row);
        } else {
            dst.copy_from_slice(&bg_row);
        }
    }
    frame
}

fn build_click_template_nv12(
    frame_len: usize,
    width: usize,
    height: usize,
    box_rect: (usize, usize, usize, usize),
    box_yuv: (u8, u8, u8),
) -> Vec<u8> {
    let (box_x, box_y, box_w, box_h) = box_rect;
    let (box_y_val, box_u_val, box_v_val) = box_yuv;
    let y_plane_len = width * height;
    let mut frame = vec![0u8; frame_len];
    let (y_plane, uv_plane) = frame.split_at_mut(y_plane_len);

    // Dark slate background in BT.709/BT.601 studio range: Y=42, U=128, V=128.
    y_plane.fill(42);
    uv_plane.fill(128);

    let y_end = (box_y + box_h).min(height);
    let x_end = (box_x + box_w).min(width);
    for y in box_y..y_end {
        y_plane[y * width + box_x..y * width + x_end].fill(box_y_val);
    }

    let uv_x_start = box_x & !1;
    let uv_x_end = x_end & !1;
    for uv_y in (box_y / 2)..(y_end / 2) {
        let row = &mut uv_plane[uv_y * width..uv_y * width + width];
        let mut x = uv_x_start;
        while x + 1 < uv_x_end {
            row[x] = box_u_val;
            row[x + 1] = box_v_val;
            x += 2;
        }
    }

    frame
}

impl FrameSource for ReactiveClickFrameSource {
    fn source_info(&self) -> &CaptureSourceInfo {
        &self.info
    }

    fn next_frame(&mut self) -> Result<CapturedFrame, CaptureError> {
        if self.stopped {
            return Err(CaptureError::EndOfStream);
        }

        if self.pace_realtime {
            let origin = *self.pacing_origin.get_or_insert_with(Instant::now);
            if self.sequence > 0 {
                let frame_interval_ns = 1_000_000_000u128 / u128::from(self.fps);
                let target_ns = frame_interval_ns.saturating_mul(u128::from(self.sequence));
                let target_offset =
                    Duration::from_nanos(u64::try_from(target_ns).unwrap_or(u64::MAX));
                let deadline = origin + target_offset;
                let now = Instant::now();
                if deadline > now {
                    std::thread::sleep(deadline - now);
                }
            }
        } else if self.sequence > 0 {
            // Brief yield keeps continuous unpaced streaming from saturating loopback UDP buffers.
            std::thread::sleep(Duration::from_millis(1));
        }

        let capture_start_us = self.elapsed_us();
        let toggles = self.toggle_counter.load(Ordering::Acquire);
        let mut data = if toggles.is_multiple_of(2) {
            self.dark_template.clone()
        } else {
            self.green_template.clone()
        };

        // Paint a narrow moving marker outside the center target box so video motion is live.
        if self.bar_max_x >= 4 {
            let bar_w = 4usize;
            let span = self.bar_max_x - bar_w + 1;
            let bar_x = (self.sequence as usize * 3) % span;
            let bar_h = (self.height as usize).min(64);
            match self.info.pixel_format {
                CapturePixelFormat::Bgra8 => {
                    let row_bytes = self.width as usize * 4;
                    for y in 0..bar_h {
                        let start = y * row_bytes + bar_x * 4;
                        for px in data[start..start + bar_w * 4].as_chunks_mut::<4>().0 {
                            *px = CLICK_BAR_BGRA;
                        }
                    }
                }
                CapturePixelFormat::Nv12 => {
                    let w = self.width as usize;
                    for y in 0..bar_h {
                        let start = y * w + bar_x;
                        data[start..start + bar_w].fill(210);
                    }
                }
                CapturePixelFormat::Rgb24 => {}
            }
        }

        let capture_done_us = self.elapsed_us().max(capture_start_us);
        let frame = CapturedFrame {
            sequence: self.sequence,
            width: self.width,
            height: self.height,
            pixel_format: self.info.pixel_format,
            capture_start_us,
            capture_done_us,
            data,
        };
        self.sequence = self.sequence.saturating_add(1);
        Ok(frame)
    }

    fn stop(&mut self) {
        self.stopped = true;
    }
}

/// Pixel-preserving deterministic fake H.264 encoder for fast `click-latency-bench --encoder fake --decoder fake`
/// runs. Embeds the sampled center pixel `[B, G, R, A]` into a valid Annex-B packet trailer.
struct ClickBenchFakeEncoder {
    config: EncoderConfig,
    frames_encoded: u64,
}

impl ClickBenchFakeEncoder {
    fn new(config: EncoderConfig) -> Result<Self, MediaError> {
        config.validate()?;
        Ok(Self {
            config,
            frames_encoded: 0,
        })
    }
}

impl VideoEncoder for ClickBenchFakeEncoder {
    fn backend(&self) -> EncoderBackendKind {
        EncoderBackendKind::Fake
    }

    fn codec(&self) -> Codec {
        Codec::H264
    }

    fn encode(&mut self, frame: &RawFrame) -> Result<Vec<EncodedPacket>, MediaError> {
        let interval = u64::from(self.config.keyframe_interval.max(1));
        let is_keyframe = self.frames_encoded.is_multiple_of(interval);
        self.frames_encoded = self.frames_encoded.saturating_add(1);

        let w = frame.dimensions.width as usize;
        let h = frame.dimensions.height as usize;
        let center_offset = ((h / 2) * w + (w / 2)) * 4;
        let center_bgra = if center_offset + 4 <= frame.data.len() {
            [
                frame.data[center_offset],
                frame.data[center_offset + 1],
                frame.data[center_offset + 2],
                frame.data[center_offset + 3],
            ]
        } else {
            CLICK_DARK_BGRA
        };

        let mut payload = Vec::with_capacity(if is_keyframe { 40 } else { 20 });
        if is_keyframe {
            payload.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xC0, 0x1F]);
            payload.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, 0x80]);
            payload.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84]);
        } else {
            payload.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x41, 0x9A, 0x24]);
        }
        payload.extend_from_slice(&frame.sequence.to_be_bytes());
        payload.extend_from_slice(&center_bgra);

        let encode_start_us = frame.timestamps.capture_done_us;
        let encode_done_us = encode_start_us.saturating_add(100);

        Ok(vec![EncodedPacket {
            sequence: frame.sequence,
            codec: Codec::H264,
            backend: EncoderBackendKind::Fake,
            is_keyframe,
            capture_start_us: frame.timestamps.capture_start_us,
            capture_done_us: frame.timestamps.capture_done_us,
            encode_start_us,
            encode_done_us,
            payload,
        }])
    }

    fn finish(&mut self) -> Result<Vec<EncodedPacket>, MediaError> {
        Ok(Vec::new())
    }
}

/// Companion pixel-preserving fake H.264 decoder for [`ClickBenchFakeEncoder`].
struct ClickBenchFakeDecoder {
    dimensions: VideoDimensions,
    frame_len: usize,
    seen_keyframe: bool,
}

impl ClickBenchFakeDecoder {
    fn new(dimensions: VideoDimensions) -> Result<Self, MediaError> {
        VideoDimensions::new(dimensions.width, dimensions.height)?;
        let frame_len = PixelFormat::Bgra8
            .bytes_per_frame(dimensions.width, dimensions.height)
            .ok_or_else(|| MediaError::InvalidDimensions {
                width: dimensions.width,
                height: dimensions.height,
                reason: "dimensions overflow BGRA8 frame length".to_string(),
            })?;
        Ok(Self {
            dimensions,
            frame_len,
            seen_keyframe: false,
        })
    }
}

impl VideoDecoder for ClickBenchFakeDecoder {
    fn backend(&self) -> DecoderBackendKind {
        DecoderBackendKind::Fake
    }

    fn decode(&mut self, packet: &EncodedPacket) -> Result<Vec<DecodedFrame>, MediaError> {
        if !self.seen_keyframe {
            if !packet.is_keyframe {
                return Ok(Vec::new());
            }
            self.seen_keyframe = true;
        }
        let color = if packet.payload.len() >= 4 {
            let tail = &packet.payload[packet.payload.len() - 4..];
            [tail[0], tail[1], tail[2], tail[3]]
        } else {
            CLICK_DARK_BGRA
        };
        let mut data = vec![0u8; self.frame_len];
        for px in data.as_chunks_mut::<4>().0 {
            *px = color;
        }
        let decode_start_us = packet.encode_done_us;
        let decode_done_us = decode_start_us.saturating_add(100);
        Ok(vec![DecodedFrame {
            sequence: packet.sequence,
            dimensions: self.dimensions,
            pixel_format: PixelFormat::Bgra8,
            backend: DecoderBackendKind::Fake,
            is_keyframe: packet.is_keyframe,
            capture_start_us: packet.capture_start_us,
            capture_done_us: packet.capture_done_us,
            encode_start_us: packet.encode_start_us,
            encode_done_us: packet.encode_done_us,
            decode_start_us,
            decode_done_us,
            data,
        }])
    }

    fn flush(&mut self) -> Result<Vec<DecodedFrame>, MediaError> {
        Ok(Vec::new())
    }
}

struct SharedFakeInjector {
    inner: Arc<Mutex<FakeInputInjector>>,
}

impl SharedFakeInjector {
    fn lock_inner(&self) -> MutexGuard<'_, FakeInputInjector> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl InputInjector for SharedFakeInjector {
    fn backend_kind(&self) -> InputBackendKind {
        InputBackendKind::Fake
    }

    fn move_pointer_absolute(&mut self, x_norm: u16, y_norm: u16) -> Result<(), InputError> {
        self.lock_inner().move_pointer_absolute(x_norm, y_norm)
    }

    fn mouse_button(
        &mut self,
        button: MouseButton,
        state: ButtonState,
        x_norm: u16,
        y_norm: u16,
    ) -> Result<(), InputError> {
        self.lock_inner()
            .mouse_button(button, state, x_norm, y_norm)
    }

    fn scroll(&mut self, dx_120: i32, dy_120: i32) -> Result<(), InputError> {
        self.lock_inner().scroll(dx_120, dy_120)
    }

    fn key_event(
        &mut self,
        evdev_code: u16,
        state: KeyState,
        modifiers: ModifierFlags,
    ) -> Result<(), InputError> {
        self.lock_inner().key_event(evdev_code, state, modifiers)
    }

    fn unicode_text(&mut self, text: &str) -> Result<(), InputError> {
        self.lock_inner().unicode_text(text)
    }

    fn release_all(&mut self) -> Result<(), InputError> {
        self.lock_inner().release_all()
    }

    fn stop(&mut self) {
        self.lock_inner().stop();
    }
}

struct LiveClickClientPipeline {
    frame_rx: mpsc::Receiver<(DecodedFrame, Instant)>,
    stop_tx: watch::Sender<bool>,
    recv_task: tokio::task::JoinHandle<Result<(), M2Error>>,
    decode_task: tokio::task::JoinHandle<Result<(), M2Error>>,
}

impl LiveClickClientPipeline {
    fn start(mut session: ClientVideoSession, mut decoder: Box<dyn VideoDecoder>) -> Self {
        let codec = session.negotiated().codec;
        let encoder_backend = session.video_params().encoder_backend;
        let (pkt_tx, mut pkt_rx) = mpsc::channel::<EncodedPacket>(2);
        let (frame_tx, frame_rx) = mpsc::channel::<(DecodedFrame, Instant)>(2);
        let (stop_tx, mut stop_rx) = watch::channel(false);

        let decode_task = tokio::task::spawn_blocking(move || -> Result<(), M2Error> {
            while let Some(packet) = pkt_rx.blocking_recv() {
                let decoded_frames = decoder.decode(&packet)?;
                let decoded_at = Instant::now();
                for frame in decoded_frames {
                    if frame_tx.blocking_send((frame, decoded_at)).is_err() {
                        return Ok(());
                    }
                }
            }
            Ok(())
        });

        let recv_task = tokio::spawn(async move {
            let mut result = Ok(());
            loop {
                tokio::select! {
                    ev = session.recv_next_frame() => {
                        match ev {
                            Ok(ClientRecvEvent::Frame { frame, .. }) => {
                                let packet = frame.into_encoded_packet(codec, encoder_backend);
                                if pkt_tx.send(packet).await.is_err() {
                                    break;
                                }
                            }
                            Ok(ClientRecvEvent::Ended { .. }) => break,
                            Err(err) => {
                                result = Err(M2Error::Transport(err));
                                break;
                            }
                        }
                    }
                    changed = stop_rx.changed() => {
                        if changed.is_err() || *stop_rx.borrow() {
                            let _ = session.send_session_end("click latency benchmark complete").await;
                            break;
                        }
                    }
                }
            }
            drop(pkt_tx);
            session.close();
            result
        });

        Self {
            frame_rx,
            stop_tx,
            recv_task,
            decode_task,
        }
    }

    async fn stop(self) {
        let _ = self.stop_tx.send(true);
        drop(self.frame_rx);
        let _ = tokio::time::timeout(Duration::from_secs(2), self.recv_task).await;
        let _ = tokio::time::timeout(Duration::from_secs(2), self.decode_task).await;
    }
}

/// Runs a real-clock click-to-display latency benchmark over QUIC loopback (including live M3
/// remote input functional verification) or against a live remote host running
/// `scripts/click-latency-target.py`.
///
/// # Errors
///
/// Returns [`M2Error`] if configuration validation, encoder/decoder setup, QUIC handshake,
/// `INPUT_CONTROL` negotiation, or transport/decode streaming fails.
pub async fn run_click_latency_bench(
    config: &ClickLatencyBenchConfig,
) -> Result<ClickLatencyBenchReport, M2Error> {
    if config.clicks == 0 {
        return Err(M2Error::Cli(
            "`--clicks` must be greater than zero".to_string(),
        ));
    }
    if config.timeout_ms == 0 {
        return Err(M2Error::Cli(
            "`--timeout-ms` must be greater than zero".to_string(),
        ));
    }
    if !config.color_threshold.is_finite() || config.color_threshold <= 0.0 {
        return Err(M2Error::Cli(
            "`--color-threshold` must be a finite number greater than zero".to_string(),
        ));
    }

    if let Some(remote_addr) = config.connect {
        return run_click_latency_bench_remote(config, remote_addr).await;
    }
    run_click_latency_bench_loopback(config).await
}

async fn run_click_latency_bench_loopback(
    config: &ClickLatencyBenchConfig,
) -> Result<ClickLatencyBenchReport, M2Error> {
    let dimensions = VideoDimensions::new(config.width, config.height)?;
    let use_fake_media = match (config.encoder, config.decoder) {
        (EncoderChoice::Fake, DecoderChoice::Fake) => true,
        (EncoderChoice::Fake, _) | (_, DecoderChoice::Fake) => {
            return Err(M2Error::Cli(
                "`click-latency-bench` requires both `--encoder fake` and `--decoder fake` together, or real H.264 encoder/decoder backends".to_string(),
            ));
        }
        _ => false,
    };

    let toggle_counter = Arc::new(AtomicU64::new(0));
    let capture_format = if use_fake_media {
        CapturePixelFormat::Bgra8
    } else {
        preferred_wayland_capture_format(config.width, config.height)
    };
    let source = ReactiveClickFrameSource::with_pixel_format(
        config.width,
        config.height,
        config.fps,
        capture_format,
        config.pace_realtime,
        Arc::clone(&toggle_counter),
    )?;

    let enc_config = EncoderConfig {
        dimensions,
        fps: config.fps,
        bitrate_kbps: config.bitrate_kbps,
        keyframe_interval: host_keyframe_interval(config.fps),
        input_format: convert_pixel_format(capture_format),
        vaapi_device: None,
    };

    let (encoder, encoder_backend, encoder_hw, preferred_codec, mut warnings): (
        Box<dyn VideoEncoder + Send>,
        EncoderBackendKind,
        bool,
        Codec,
        Vec<String>,
    ) = if use_fake_media {
        (
            Box::new(ClickBenchFakeEncoder::new(enc_config)?),
            EncoderBackendKind::Fake,
            false,
            Codec::H264,
            Vec::new(),
        )
    } else {
        let built = build_encoder(config.encoder, enc_config)?;
        (
            built.encoder,
            built.negotiated.backend,
            built.negotiated.backend.is_hardware(),
            built.negotiated.codec,
            built.warnings,
        )
    };

    let video_params = VideoStreamParams {
        width: config.width,
        height: config.height,
        fps: config.fps,
        encoder_backend,
        hardware_accelerated: encoder_hw,
    };
    let offer = negotiation_offer_for_codec(true, true, preferred_codec);

    let server = QuicVideoServer::bind(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        HostStreamConfig {
            offer: offer.clone(),
            video: video_params.clone(),
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )?;
    let server_addr = server.local_addr()?;
    let fingerprint = server.fingerprint();

    let (host_session, mut client_session) = tokio::try_join!(
        server.accept_session(),
        ClientVideoSession::connect(
            server_addr,
            ClientConnectConfig {
                offer,
                preferred_width: config.width,
                preferred_height: config.height,
                preferred_fps: config.fps,
                network_policy: NetworkPolicy::TailscaleOrLoopback,
                trust_policy: TrustPolicy::PinnedFingerprint(fingerprint),
                reassembler: FrameReassemblerConfig::default(),
            }
        )
    )?;

    let input_negotiated = host_session.input_enabled() && client_session.input_enabled();
    if !input_negotiated {
        server.close();
        return Err(M2Error::Transport(TransportError::InputDisabled));
    }

    let protocol_version = client_session.negotiated().version.to_string();
    let codec = client_session.negotiated().codec.as_str().to_string();
    let decoder_dims = VideoDimensions::new(
        client_session.video_params().width,
        client_session.video_params().height,
    )?;
    let decoder: Box<dyn VideoDecoder> = if use_fake_media {
        Box::new(ClickBenchFakeDecoder::new(decoder_dims)?)
    } else {
        build_decoder_with_format(
            config.decoder,
            decoder_dims,
            convert_pixel_format(capture_format),
        )?
    };
    let decoder_backend = decoder.backend().as_str().to_string();
    let decoder_hw = decoder.is_hardware();

    let click_toggles = Arc::clone(&toggle_counter);
    let shared_fake = Arc::new(Mutex::new(FakeInputInjector::new().with_click_callback(
        Box::new(move |button, state, _x, _y| {
            if button == MouseButton::Left && state == ButtonState::Pressed {
                click_toggles.fetch_add(1, Ordering::Release);
            }
        }),
    )));
    let host_injector = Box::new(SharedFakeInjector {
        inner: Arc::clone(&shared_fake),
    });

    let (host_stop_tx, host_stop_rx) = watch::channel(false);
    let host_task = tokio::spawn(run_host_stream_with_input(
        host_session,
        Box::new(source),
        encoder,
        HostStreamRunParams {
            video: video_params,
            max_frames: 0,
            warnings: Vec::new(),
            quality_profile: QualityProfile::Auto,
            initial_bitrate_kbps: None,
        },
        host_injector,
        Some(host_stop_rx),
    ));

    let mut input_sender = client_session.take_input_sender()?;
    let mut pipeline = LiveClickClientPipeline::start(client_session, decoder);

    let roi = PixelRegion::center_box(
        decoder_dims.width,
        decoder_dims.height,
        CLICK_DETECT_ROI_SIZE,
    )?;
    let mut detector = RegionColorDetector::new(roi, config.color_threshold)?;
    let mut collector = ClickLatencyCollector::new();
    let mut frames_decoded = 0u64;
    let mut last_frame_at: Option<Instant> = None;

    // Wait for initial live decoded frame so the video pipeline is warm and baseline ROI is set.
    let warmup_timeout = Duration::from_millis(config.timeout_ms.max(3000));
    wait_for_initial_frame(
        &mut pipeline.frame_rx,
        &mut detector,
        &mut collector,
        &mut frames_decoded,
        &mut last_frame_at,
        warmup_timeout,
    )
    .await?;

    // Phase 1: M3 functional verification over the live QUIC loopback session.
    let mut pointer_seq = 1u64;
    let mut event_seq = 1u64;
    let functional_checks = {
        let mut tracker = ClickBenchTracker {
            frame_rx: &mut pipeline.frame_rx,
            detector: &mut detector,
            collector: &mut collector,
            frames_decoded: &mut frames_decoded,
            last_frame_at: &mut last_frame_at,
        };
        let checks = run_m3_functional_verification(
            &mut input_sender,
            &shared_fake,
            &mut tracker,
            &mut pointer_seq,
            &mut event_seq,
        )
        .await?;

        // Phase 2: Real-clock single-machine click-to-display latency probes.
        run_click_trials(
            config.clicks,
            Duration::from_millis(config.timeout_ms),
            Duration::from_millis(0),
            &mut input_sender,
            &mut tracker,
            &mut event_seq,
        )
        .await?;
        checks
    };

    let _ = input_sender
        .send_input_event(&InputEvent {
            sequence: event_seq,
            client_ts_us: 0,
            payload: InputEventPayload::ReleaseAll,
        })
        .await;
    input_sender.finish();

    pipeline.stop().await;
    let _ = host_stop_tx.send(true);
    if let Ok(Ok(Ok(host_report))) = tokio::time::timeout(Duration::from_secs(3), host_task).await {
        warnings.extend(host_report.warnings);
    }
    server.close();

    Ok(ClickLatencyBenchReport {
        schema_version: SCHEMA_VERSION,
        mode: "click-latency-bench-loopback".to_string(),
        platform: current_platform_id(),
        protocol_version,
        codec,
        encoder_backend: encoder_backend.as_str().to_string(),
        encoder_hardware_accelerated: encoder_hw,
        decoder_backend,
        decoder_hardware_accelerated: decoder_hw,
        width: decoder_dims.width,
        height: decoder_dims.height,
        target_fps: config.fps,
        network_path: "loopback".to_string(),
        click_latency: collector.summarize(),
        functional_checks: Some(functional_checks),
        frames_decoded,
        warnings,
    })
}

async fn run_click_latency_bench_remote(
    config: &ClickLatencyBenchConfig,
    remote_addr: SocketAddr,
) -> Result<ClickLatencyBenchReport, M2Error> {
    let fingerprint = config.fingerprint.ok_or_else(|| {
        M2Error::Cli(
            "`click-latency-bench` with `--connect <ip:port>` requires `--fingerprint <sha256>`"
                .to_string(),
        )
    })?;
    let network_policy = if config.allow_loopback {
        NetworkPolicy::TailscaleOrLoopback
    } else {
        NetworkPolicy::TailscaleOnly
    };

    let mut client_session = ClientVideoSession::connect(
        remote_addr,
        ClientConnectConfig {
            offer: negotiation_offer(true),
            preferred_width: config.width,
            preferred_height: config.height,
            preferred_fps: config.fps,
            network_policy,
            trust_policy: TrustPolicy::PinnedFingerprint(fingerprint),
            reassembler: FrameReassemblerConfig::default(),
        },
    )
    .await?;

    if !client_session.input_enabled() {
        client_session.close();
        return Err(M2Error::Transport(TransportError::InputDisabled));
    }

    let protocol_version = client_session.negotiated().version.to_string();
    let codec = client_session.negotiated().codec.as_str().to_string();
    let video_params = client_session.video_params().clone();
    let network_path = detect_network_path_label(client_session.remote_addr()).await;

    let decoder_dims = VideoDimensions::new(video_params.width, video_params.height)?;
    let decode_format = convert_pixel_format(preferred_wayland_capture_format(
        video_params.width,
        video_params.height,
    ));
    let decoder = build_decoder_with_format(config.decoder, decoder_dims, decode_format)?;
    let decoder_backend = decoder.backend().as_str().to_string();
    let decoder_hw = decoder.is_hardware();

    let mut input_sender = client_session.take_input_sender()?;
    let mut pipeline = LiveClickClientPipeline::start(client_session, decoder);

    let roi = PixelRegion::center_box(
        decoder_dims.width,
        decoder_dims.height,
        CLICK_DETECT_ROI_SIZE,
    )?;
    let mut detector = RegionColorDetector::new(roi, config.color_threshold)?;
    let mut collector = ClickLatencyCollector::new();
    let mut frames_decoded = 0u64;
    let mut last_frame_at: Option<Instant> = None;

    let warmup_timeout = Duration::from_millis(config.timeout_ms.max(4000));
    wait_for_initial_frame(
        &mut pipeline.frame_rx,
        &mut detector,
        &mut collector,
        &mut frames_decoded,
        &mut last_frame_at,
        warmup_timeout,
    )
    .await?;

    let mut event_seq = 1u64;
    {
        let mut tracker = ClickBenchTracker {
            frame_rx: &mut pipeline.frame_rx,
            detector: &mut detector,
            collector: &mut collector,
            frames_decoded: &mut frames_decoded,
            last_frame_at: &mut last_frame_at,
        };
        run_click_trials(
            config.clicks,
            Duration::from_millis(config.timeout_ms),
            Duration::from_millis(15),
            &mut input_sender,
            &mut tracker,
            &mut event_seq,
        )
        .await?;
    }

    let _ = input_sender
        .send_input_event(&InputEvent {
            sequence: event_seq,
            client_ts_us: 0,
            payload: InputEventPayload::ReleaseAll,
        })
        .await;
    input_sender.finish();
    pipeline.stop().await;

    Ok(ClickLatencyBenchReport {
        schema_version: SCHEMA_VERSION,
        mode: "click-latency-bench-remote".to_string(),
        platform: current_platform_id(),
        protocol_version,
        codec,
        encoder_backend: video_params.encoder_backend.as_str().to_string(),
        encoder_hardware_accelerated: video_params.hardware_accelerated,
        decoder_backend,
        decoder_hardware_accelerated: decoder_hw,
        width: video_params.width,
        height: video_params.height,
        target_fps: video_params.fps,
        network_path,
        click_latency: collector.summarize(),
        functional_checks: None,
        frames_decoded,
        warnings: Vec::new(),
    })
}

fn sample_decoded_frame_region(
    frame: &DecodedFrame,
    roi: PixelRegion,
) -> Result<RgbColor, M2Error> {
    match frame.pixel_format {
        PixelFormat::Bgra8 => Ok(sample_bgra_region(
            &frame.data,
            frame.dimensions.width,
            frame.dimensions.height,
            roi,
        )?),
        PixelFormat::Nv12 => {
            let w = frame.dimensions.width as usize;
            let h = frame.dimensions.height as usize;
            let y_plane_len = w * h;
            let x0 = roi.x as usize;
            let y0 = roi.y as usize;
            let x1 = x0 + roi.width as usize;
            let y1 = y0 + roi.height as usize;
            if x1 > w || y1 > h || frame.data.len() < y_plane_len + (w * (h / 2)) {
                return Err(M2Error::Input(InputError::InvalidArgument(
                    "NV12 ROI exceeds decoded frame bounds".to_string(),
                )));
            }
            let mut sum_y = 0u64;
            let mut sum_u = 0u64;
            let mut sum_v = 0u64;
            let mut count = 0u64;
            for y in y0..y1 {
                let y_row = y * w;
                let uv_row = y_plane_len + (y / 2) * w;
                for x in x0..x1 {
                    let uv_off = uv_row + (x & !1);
                    sum_y += u64::from(frame.data[y_row + x]);
                    sum_u += u64::from(frame.data[uv_off]);
                    sum_v += u64::from(frame.data[uv_off + 1]);
                    count += 1;
                }
            }
            if count == 0 {
                return Err(M2Error::Input(InputError::InvalidArgument(
                    "NV12 ROI has zero pixels".to_string(),
                )));
            }
            let yf = (sum_y as f64) / (count as f64);
            let cb = (sum_u as f64) / (count as f64) - 128.0;
            let cr = (sum_v as f64) / (count as f64) - 128.0;
            let r = (yf + 1.5748 * cr).clamp(0.0, 255.0);
            let g = (yf - 0.1873 * cb - 0.4681 * cr).clamp(0.0, 255.0);
            let b = (yf + 1.8556 * cb).clamp(0.0, 255.0);
            Ok(RgbColor { r, g, b })
        }
        PixelFormat::Rgb24 => {
            let w = frame.dimensions.width as usize;
            let h = frame.dimensions.height as usize;
            let x0 = roi.x as usize;
            let y0 = roi.y as usize;
            let x1 = x0 + roi.width as usize;
            let y1 = y0 + roi.height as usize;
            if x1 > w || y1 > h || frame.data.len() < w * h * 3 {
                return Err(M2Error::Input(InputError::InvalidArgument(
                    "RGB24 ROI exceeds decoded frame bounds".to_string(),
                )));
            }
            let mut sum_r = 0u64;
            let mut sum_g = 0u64;
            let mut sum_b = 0u64;
            let mut count = 0u64;
            for y in y0..y1 {
                let row = y * w * 3;
                for x in x0..x1 {
                    let off = row + x * 3;
                    sum_r += u64::from(frame.data[off]);
                    sum_g += u64::from(frame.data[off + 1]);
                    sum_b += u64::from(frame.data[off + 2]);
                    count += 1;
                }
            }
            let denom = count.max(1) as f64;
            Ok(RgbColor {
                r: (sum_r as f64) / denom,
                g: (sum_g as f64) / denom,
                b: (sum_b as f64) / denom,
            })
        }
    }
}

async fn wait_for_initial_frame(
    frame_rx: &mut mpsc::Receiver<(DecodedFrame, Instant)>,
    detector: &mut RegionColorDetector,
    collector: &mut ClickLatencyCollector,
    frames_decoded: &mut u64,
    last_frame_at: &mut Option<Instant>,
    timeout: Duration,
) -> Result<(), M2Error> {
    let maybe_frame = tokio::time::timeout(timeout, frame_rx.recv())
        .await
        .map_err(|_| {
            M2Error::Sink(
                "timed out waiting for initial decoded video frame in click-latency-bench"
                    .to_string(),
            )
        })?;
    let Some((frame, decoded_at)) = maybe_frame else {
        return Err(M2Error::Sink(
            "video stream ended before initial decoded frame arrived".to_string(),
        ));
    };
    *frames_decoded = frames_decoded.saturating_add(1);
    if let Some(prev) = *last_frame_at {
        collector.record_frame_gap(decoded_at.saturating_duration_since(prev));
    }
    *last_frame_at = Some(decoded_at);
    let color = sample_decoded_frame_region(&frame, detector.roi())?;
    let _ = detector.observe_color(color);
    Ok(())
}

fn drain_pending_frames_and_refresh_baseline(
    frame_rx: &mut mpsc::Receiver<(DecodedFrame, Instant)>,
    detector: &mut RegionColorDetector,
    collector: &mut ClickLatencyCollector,
    frames_decoded: &mut u64,
    last_frame_at: &mut Option<Instant>,
) -> Result<(), M2Error> {
    let mut latest_frame: Option<DecodedFrame> = None;
    while let Ok((frame, decoded_at)) = frame_rx.try_recv() {
        *frames_decoded = frames_decoded.saturating_add(1);
        if let Some(prev) = *last_frame_at {
            collector.record_frame_gap(decoded_at.saturating_duration_since(prev));
        }
        *last_frame_at = Some(decoded_at);
        latest_frame = Some(frame);
    }
    if let Some(frame) = latest_frame {
        let color = sample_decoded_frame_region(&frame, detector.roi())?;
        detector.set_baseline(color);
    }
    Ok(())
}

struct ClickBenchTracker<'a> {
    frame_rx: &'a mut mpsc::Receiver<(DecodedFrame, Instant)>,
    detector: &'a mut RegionColorDetector,
    collector: &'a mut ClickLatencyCollector,
    frames_decoded: &'a mut u64,
    last_frame_at: &'a mut Option<Instant>,
}

async fn run_m3_functional_verification(
    input_sender: &mut ClientInputSender,
    shared_fake: &Arc<Mutex<FakeInputInjector>>,
    tracker: &mut ClickBenchTracker<'_>,
    pointer_seq: &mut u64,
    event_seq: &mut u64,
) -> Result<M3FunctionalChecks, M2Error> {
    // 1. Send unreliable pointer datagrams on channel 1.
    for step in 0..5u16 {
        let pos = PointerPositionDatagram {
            sequence: *pointer_seq,
            x_norm: 10_000u16.saturating_add(step.saturating_mul(1_000)),
            y_norm: 20_000u16.saturating_add(step.saturating_mul(500)),
            client_ts_us: (*pointer_seq).saturating_mul(1_000),
        };
        *pointer_seq = pointer_seq.saturating_add(1);
        input_sender.send_pointer_position(pos)?;
    }

    // 2. Send mouse scroll over priority-30 InputEvents stream.
    send_reliable_payload(
        input_sender,
        event_seq,
        InputEventPayload::MouseScroll {
            dx_120: 0,
            dy_120: -120,
        },
    )
    .await?;

    // 3. Send ASCII + Polish UTF-8 diacritics ("zażółć gęślą jaźń").
    send_reliable_payload(
        input_sender,
        event_seq,
        InputEventPayload::UnicodeText {
            text: "hello".to_string(),
        },
    )
    .await?;
    send_reliable_payload(
        input_sender,
        event_seq,
        InputEventPayload::UnicodeText {
            text: "zażółć gęślą jaźń".to_string(),
        },
    )
    .await?;

    // 4. Translate & send Cmd+C (auto-translated -> Ctrl+C) and terminal Ctrl+C (preserved verbatim).
    let mut translator = InputTranslator::new(KeyMappingMode::AutoTranslate);
    let shortcut_inputs = [
        MacKeyInput {
            mac_keycode: mac::VK_ANSI_C,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::SUPER,
            characters: Some("c".to_string()),
        },
        MacKeyInput {
            mac_keycode: mac::VK_ANSI_C,
            state: KeyState::Released,
            modifiers: ModifierFlags::SUPER,
            characters: Some("c".to_string()),
        },
        MacKeyInput {
            mac_keycode: mac::VK_ANSI_C,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::CTRL,
            characters: None,
        },
        MacKeyInput {
            mac_keycode: mac::VK_ANSI_C,
            state: KeyState::Released,
            modifiers: ModifierFlags::CTRL,
            characters: None,
        },
    ];
    for key_input in &shortcut_inputs {
        for payload in translator.translate_key(key_input) {
            send_reliable_payload(input_sender, event_seq, payload).await?;
        }
    }

    // Wait briefly for host input worker to process all functional events while draining video frames.
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    loop {
        drain_pending_frames_and_refresh_baseline(
            tracker.frame_rx,
            tracker.detector,
            tracker.collector,
            tracker.frames_decoded,
            tracker.last_frame_at,
        )?;
        let checks = inspect_m3_functional_checks(shared_fake);
        if checks.all_passed() || tokio::time::Instant::now() >= deadline {
            return Ok(checks);
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn inspect_m3_functional_checks(shared_fake: &Arc<Mutex<FakeInputInjector>>) -> M3FunctionalChecks {
    let inj = shared_fake
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let pointer_datagrams_received = inj.pointer_moves();
    let scroll_verified = inj.scrolls() >= 1 && inj.total_scroll() == (0, -120);
    let polish_utf8_verified = inj.typed_texts().iter().any(|t| t == "hello")
        && inj.typed_texts().iter().any(|t| t == "zażółć gęślą jaźń");

    let actions = inj.actions();
    let mut saw_synthetic_ctrl_press = false;
    let mut ctrl_c_press_count = 0usize;
    let mut saw_cmd_c_sequence = false;
    for action in actions {
        if let RecordedInputAction::KeyEvent {
            evdev_code,
            state: KeyState::Pressed,
            modifiers,
        } = *action
        {
            if evdev_code == evdev::KEY_LEFTCTRL {
                saw_synthetic_ctrl_press = true;
            }
            if evdev_code == evdev::KEY_C
                && modifiers.contains(ModifierFlags::CTRL)
                && !modifiers.contains(ModifierFlags::SUPER)
            {
                ctrl_c_press_count += 1;
                if saw_synthetic_ctrl_press {
                    saw_cmd_c_sequence = true;
                }
            }
        }
    }

    M3FunctionalChecks {
        input_control_negotiated: true,
        pointer_datagrams_received,
        scroll_verified,
        polish_utf8_verified,
        cmd_to_ctrl_shortcut_verified: saw_cmd_c_sequence,
        terminal_ctrl_preserved_verified: ctrl_c_press_count >= 2,
    }
}

async fn send_reliable_payload(
    input_sender: &mut ClientInputSender,
    event_seq: &mut u64,
    payload: InputEventPayload,
) -> Result<(), M2Error> {
    let ev = InputEvent {
        sequence: *event_seq,
        client_ts_us: (*event_seq).saturating_mul(1_000),
        payload,
    };
    *event_seq = event_seq.saturating_add(1);
    input_sender.send_input_event(&ev).await?;
    Ok(())
}

async fn run_click_trials(
    clicks: u32,
    click_timeout: Duration,
    inter_click_delay: Duration,
    input_sender: &mut ClientInputSender,
    tracker: &mut ClickBenchTracker<'_>,
    event_seq: &mut u64,
) -> Result<(), M2Error> {
    const CENTER_NORM: u16 = 32_768;

    for trial in 0..clicks {
        if trial > 0 && !inter_click_delay.is_zero() {
            let sleep_until = tokio::time::Instant::now() + inter_click_delay;
            while tokio::time::Instant::now() < sleep_until {
                let remaining = sleep_until.saturating_duration_since(tokio::time::Instant::now());
                match tokio::time::timeout(remaining, tracker.frame_rx.recv()).await {
                    Ok(Some((frame, decoded_at))) => {
                        *tracker.frames_decoded = tracker.frames_decoded.saturating_add(1);
                        if let Some(prev) = *tracker.last_frame_at {
                            tracker
                                .collector
                                .record_frame_gap(decoded_at.saturating_duration_since(prev));
                        }
                        *tracker.last_frame_at = Some(decoded_at);
                        let color = sample_decoded_frame_region(&frame, tracker.detector.roi())?;
                        tracker.detector.set_baseline(color);
                    }
                    Ok(None) => {
                        return Err(M2Error::Sink(
                            "video stream ended before all click latency trials completed"
                                .to_string(),
                        ));
                    }
                    Err(_) => break,
                }
            }
        }

        drain_pending_frames_and_refresh_baseline(
            tracker.frame_rx,
            tracker.detector,
            tracker.collector,
            tracker.frames_decoded,
            tracker.last_frame_at,
        )?;

        let sent_at = Instant::now();
        send_reliable_payload(
            input_sender,
            event_seq,
            InputEventPayload::MouseButton {
                button: MouseButton::Left,
                state: ButtonState::Pressed,
                x_norm: CENTER_NORM,
                y_norm: CENTER_NORM,
            },
        )
        .await?;
        send_reliable_payload(
            input_sender,
            event_seq,
            InputEventPayload::MouseButton {
                button: MouseButton::Left,
                state: ButtonState::Released,
                x_norm: CENTER_NORM,
                y_norm: CENTER_NORM,
            },
        )
        .await?;

        let deadline = tokio::time::Instant::now() + click_timeout;
        let mut detected = false;
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline.saturating_duration_since(now);
            match tokio::time::timeout(remaining, tracker.frame_rx.recv()).await {
                Ok(Some((frame, decoded_at))) => {
                    *tracker.frames_decoded = tracker.frames_decoded.saturating_add(1);
                    if let Some(prev) = *tracker.last_frame_at {
                        tracker
                            .collector
                            .record_frame_gap(decoded_at.saturating_duration_since(prev));
                    }
                    *tracker.last_frame_at = Some(decoded_at);
                    let color = sample_decoded_frame_region(&frame, tracker.detector.roi())?;
                    if tracker.detector.observe_color(color).is_some() {
                        tracker
                            .collector
                            .record_click_latency(decoded_at.saturating_duration_since(sent_at));
                        detected = true;
                        break;
                    }
                }
                Ok(None) => {
                    return Err(M2Error::Sink(
                        "video stream ended while awaiting click-to-display response".to_string(),
                    ));
                }
                Err(_) => break,
            }
        }
        if !detected {
            tracker.collector.record_timeout();
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_window_candidate_ready_respects_cold_launch_and_off_space_windows() {
        let make_win = |on_screen: bool, has_title: bool| MacOsAppWindowTarget {
            window_id: 100,
            owner_pid: 42,
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 600.0,
            on_screen,
            has_title,
        };

        // On-screen windows are accepted immediately on cold or warm launches.
        assert!(macos_window_candidate_ready(
            &make_win(true, true),
            Duration::ZERO,
            false
        ));
        assert!(macos_window_candidate_ready(
            &make_win(true, false),
            Duration::ZERO,
            false
        ));

        // Existing titled off-Space windows (e.g. Desktop 2) are accepted with zero delay.
        assert!(macos_window_candidate_ready(
            &make_win(false, true),
            Duration::ZERO,
            true
        ));

        // Cold-launched titled off-screen windows wait briefly in case an on-screen window opens,
        // then proceed so apps assigned to Desktop 2 still stream cleanly.
        assert!(!macos_window_candidate_ready(
            &make_win(false, true),
            Duration::from_millis(200),
            false
        ));
        assert!(macos_window_candidate_ready(
            &make_win(false, true),
            MACOS_APP_COLD_OFFSCREEN_TITLED_GRACE,
            false
        ));

        // Untitled off-screen windows (such as AppKit's 500x500 phantom window) are deferred
        // whether or not the app was already running, preventing instant attachment to phantom
        // surfaces when an app is open with zero real windows.
        assert!(!macos_window_candidate_ready(
            &make_win(false, false),
            Duration::from_millis(500),
            false
        ));
        assert!(!macos_window_candidate_ready(
            &make_win(false, false),
            Duration::from_millis(500),
            true
        ));
        assert!(macos_window_candidate_ready(
            &make_win(false, false),
            MACOS_APP_COLD_OFFSCREEN_UNTITLED_GRACE,
            false
        ));
    }

    #[test]
    fn is_retryable_macos_app_window_error_filters_transient_from_fatal() {
        assert!(is_retryable_macos_app_window_error(&M2Error::Capture(
            CaptureError::HeadlessNoVirtualOutput("window 42 produced no video frames".into())
        )));
        assert!(is_retryable_macos_app_window_error(&M2Error::Capture(
            CaptureError::BackendUnavailable(
                "failed to start ScreenCaptureKit encoded stream: -3811".into()
            )
        )));
        assert!(!is_retryable_macos_app_window_error(&M2Error::Capture(
            CaptureError::PermissionDenied("Screen Recording permission denied".into())
        )));
        assert!(!is_retryable_macos_app_window_error(&M2Error::Capture(
            CaptureError::SessionLocked("screen is locked".into())
        )));
        assert!(!is_retryable_macos_app_window_error(&M2Error::Capture(
            CaptureError::BackendUnavailable("QuickmoteMacCapture binary not found".into())
        )));
    }

    #[test]
    fn app_resize_requests_fit_the_private_display_and_ignore_invalid_messages() {
        use crate::apps_cli::{parse_resize_request, resize_request};
        for (size, expected) in [
            ((1991, 1245), Some((1990, 1244))),
            ((3840, 2160), Some((2560, 1440))),
            ((1200, 2400), Some((800, 1600))),
            ((1, 1), Some((360, 180))),
            ((0, 1080), None),
        ] {
            assert_eq!(
                parse_resize_request(&resize_request(size.0, size.1)),
                expected
            );
        }
        let mut request = resize_request(1600, 720);
        assert_eq!(request.value, [6, 64, 2, 208]);
        request.value.pop();
        assert_eq!(parse_resize_request(&request), None);
        request = resize_request(1600, 720);
        request.tag = crate::apps_cli::TLV_APPS_REQ_LAUNCH;
        assert_eq!(parse_resize_request(&request), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn failed_app_setup_does_not_fall_back_to_the_physical_desktop() {
        use crate::cli::{parse_args, CliAction};
        let CliAction::Host(config) = parse_args(
            &[
                "host",
                "--serve",
                "--bind",
                "127.0.0.1:0",
                "--allow-loopback",
                "--source",
                "auto",
            ]
            .map(String::from),
        )
        .unwrap() else {
            unreachable!()
        };
        let entry = quickmote_apps::catalog::AppEntry {
            host_device_id: "test".into(),
            app_id: "test-app".into(),
            name: "Test".into(),
            launch_command: String::new(),
            icon_hash: String::new(),
            hidden: false,
            manual: false,
            pinned: false,
            allowed_profiles: vec![],
            os_kind: quickmote_apps::contracts::HostOsFamily::LinuxWayland,
            group: None,
            sort_order: 0,
        };
        let result = prepare_app_stream(
            config,
            Some(entry),
            None,
            ClientStreamPreferences::default(),
            None,
        );
        assert!(matches!(result, Err(reason) if reason.contains("desktop was not shared")));
    }

    #[test]
    fn stale_motion_cannot_undo_a_click_or_an_input_release() {
        let mut mailbox = HostInputMailbox::default();
        let pointer = |ts| PointerPositionDatagram {
            sequence: ts,
            x_norm: 1,
            y_norm: 2,
            client_ts_us: ts,
        };
        let click = InputEvent {
            sequence: 1,
            client_ts_us: 100,
            payload: InputEventPayload::MouseButton {
                button: MouseButton::Left,
                state: ButtonState::Pressed,
                x_norm: 3,
                y_norm: 4,
            },
        };
        mailbox.push_pointer(pointer(90));
        mailbox.push_event(click.clone());
        mailbox.push_pointer(pointer(99));
        assert!(mailbox.latest_pointer.is_none());
        mailbox.push_pointer(pointer(110));
        mailbox.push_event(InputEvent {
            sequence: 2,
            client_ts_us: 105,
            ..click
        });
        assert_eq!(mailbox.latest_pointer, Some(pointer(110)));
        mailbox.push_event(InputEvent {
            sequence: 3,
            client_ts_us: 111,
            payload: InputEventPayload::ReleaseAll,
        });
        assert_eq!(mailbox.events.len(), 3);
        assert!(mailbox.latest_pointer.is_none());
    }

    #[test]
    fn rolling_rate_window_tracks_live_fps_and_bitrate_over_sliding_window() {
        let t0 = Instant::now();
        let mut window = RollingRateWindow::new(t0, Duration::from_secs(2));
        assert_eq!(window.rates(t0), (0.0, 0.0));

        // 20 frames of 5_000 bytes each during the first 1 second (100_000 bytes / 1s = 800 kbps).
        for i in 1..=20u64 {
            let ts = t0 + Duration::from_millis(i * 50);
            window.record(ts, 5_000);
        }
        let (fps_1s, kbps_1s) = window.rates(t0 + Duration::from_secs(1));
        assert!((fps_1s - 20.0).abs() < 1e-6);
        assert!((kbps_1s - 800.0).abs() < 1e-6);

        // Advance to t = 5s and record only 10 frames of 2_500 bytes across t=3.2s..=5.0s
        // (old frames from t <= 1s are evicted; window covers 2s -> 5 fps, 100 kbps).
        for i in 1..=10u64 {
            let ts = t0 + Duration::from_millis(3_000 + i * 200);
            window.record(ts, 2_500);
        }
        let (fps_5s, kbps_5s) = window.rates(t0 + Duration::from_secs(5));
        assert!((fps_5s - 5.0).abs() < 1e-6);
        assert!((kbps_5s - 100.0).abs() < 1e-6);
    }

    #[test]
    fn live_host_abr_backs_off_on_loss_and_recovers_after_clean_intervals() {
        let base_stats = HostTransportStats {
            rtt: Duration::from_millis(31),
            cwnd_bytes: 120_000,
            sent_packets: 0,
            lost_packets: 0,
            congestion_events: 0,
            datagram_send_buffer_space: 1024 * 1024,
        };
        let mut abr = LiveHostAbrState::new(30_000, base_stats);

        // Severe keyframe request burst + 10% packet loss triggers gentle -22% backoff.
        let congested = HostTransportStats {
            sent_packets: 200,
            lost_packets: 20,
            congestion_events: 3,
            ..base_stats
        };
        let (prev, next, loss_pct, delta_kf) = abr
            .update(congested, 2)
            .expect("congestion must trigger bitrate backoff");
        assert_eq!(prev, 30_000);
        assert!(next <= 23_400);
        assert!(loss_pct >= 9.9);
        assert_eq!(delta_kf, 2);

        // Clean intervals below ramp threshold keep bitrate steady.
        let mut sent = 200u64;
        for _ in 0..(HOST_ABR_CLEAN_INTERVALS_FOR_RAMP - 1) {
            sent += 100;
            let clean = HostTransportStats {
                sent_packets: sent,
                lost_packets: 20,
                congestion_events: 3,
                ..base_stats
            };
            assert!(abr.update(clean, 2).is_none());
        }

        // Next clean interval triggers a gentle upward ramp.
        sent += 100;
        let clean_ramp = HostTransportStats {
            sent_packets: sent,
            lost_packets: 20,
            congestion_events: 3,
            ..base_stats
        };
        let (prev_up, next_up, loss_up, kf_up) = abr
            .update(clean_ramp, 2)
            .expect("sustained clean link must ramp bitrate up");
        assert_eq!(prev_up, next);
        assert!(next_up > prev_up);
        assert!(next_up <= 30_000);
        assert!((loss_up - 0.0).abs() < 1e-6);
        assert_eq!(kf_up, 0);
    }

    #[test]
    fn live_host_abr_uses_fixed_floor_and_ignores_clean_non_network_state() {
        let base_stats = HostTransportStats {
            rtt: Duration::from_millis(8),
            cwnd_bytes: 512_000,
            sent_packets: 100,
            lost_packets: 0,
            congestion_events: 0,
            datagram_send_buffer_space: 2 * 1024 * 1024,
        };
        let mut abr = LiveHostAbrState::new(48_000, base_stats);
        assert_eq!(abr.min_bitrate_kbps(), HOST_ABR_MIN_BITRATE_FLOOR_KBPS);

        // Low-bitrate configs below the 2_000 kbps floor clamp min_bitrate_kbps cleanly to max.
        let low_abr = LiveHostAbrState::new(1_200, base_stats);
        assert_eq!(low_abr.min_bitrate_kbps(), 1_200);

        // Clean network link with 0 network keyframe requests (e.g. client backpressure filtered out)
        // must keep full 48 Mbps bitrate untouched.
        let clean = HostTransportStats {
            sent_packets: 400,
            ..base_stats
        };
        assert!(abr.update(clean, 0).is_none());
        assert_eq!(abr.current_bitrate_kbps, 48_000);
    }

    #[test]
    fn live_host_abr_backs_off_45mbps_stream_below_7500kbps_down_to_2000kbps_under_sustained_loss()
    {
        let base_stats = HostTransportStats {
            rtt: Duration::from_millis(12),
            cwnd_bytes: 1_000_000,
            sent_packets: 0,
            lost_packets: 0,
            congestion_events: 0,
            datagram_send_buffer_space: 2 * 1024 * 1024,
        };
        let mut abr = LiveHostAbrState::new(45_000, base_stats);
        assert_eq!(abr.min_bitrate_kbps(), 2_000);

        let mut sent = 0u64;
        let mut lost = 0u64;
        let mut cong = 0u64;
        let mut kf = 0u64;
        for _ in 0..40 {
            sent += 200;
            lost += 20;
            cong += 2;
            kf += 2;
            let congested = HostTransportStats {
                sent_packets: sent,
                lost_packets: lost,
                congestion_events: cong,
                ..base_stats
            };
            let _ = abr.update(congested, kf);
        }

        assert!(
            abr.current_bitrate_kbps() < 7_500,
            "45 Mbps stream must back off below 7,500 kbps under sustained loss, got {}",
            abr.current_bitrate_kbps()
        );
        assert_eq!(abr.current_bitrate_kbps(), 2_000);
    }

    #[test]
    fn live_host_abr_enforces_one_interval_backoff_cooldown() {
        let base_stats = HostTransportStats {
            rtt: Duration::from_millis(12),
            cwnd_bytes: 512_000,
            sent_packets: 0,
            lost_packets: 0,
            congestion_events: 0,
            datagram_send_buffer_space: 2 * 1024 * 1024,
        };
        let mut abr = LiveHostAbrState::new(30_000, base_stats);

        // Tick 1: mild congestion (-12% -> 26_400) sets 1-interval cooldown.
        let mild_1 = HostTransportStats {
            sent_packets: 100,
            lost_packets: 2,
            congestion_events: 1,
            ..base_stats
        };
        let (prev1, next1, _, _) = abr
            .update(mild_1, 1)
            .expect("first mild congestion tick must back off");
        assert_eq!(prev1, 30_000);
        assert_eq!(next1, 26_400);

        // Tick 2: consecutive congestion tick is absorbed by the 1-interval cooldown.
        let mild_2 = HostTransportStats {
            sent_packets: 200,
            lost_packets: 12,
            congestion_events: 3,
            ..base_stats
        };
        assert!(
            abr.update(mild_2, 3).is_none(),
            "cooldown must prevent back-to-back double backoff"
        );
        assert_eq!(abr.current_bitrate_kbps(), 26_400);

        // Tick 3: persistent congestion after cooldown expires backs off again (-22% severe).
        let severe_3 = HostTransportStats {
            sent_packets: 300,
            lost_packets: 22,
            congestion_events: 5,
            ..base_stats
        };
        let (prev3, next3, _, _) = abr
            .update(severe_3, 5)
            .expect("persistent congestion after cooldown must back off again");
        assert_eq!(prev3, 26_400);
        assert_eq!(next3, (26_400 * 78) / 100);
    }

    #[test]
    fn keyframe_throttle_allows_100ms_normal_and_widens_to_250ms_during_storm() {
        let mut throttle = KeyframeThrottle::new();
        let t0 = Instant::now();

        // First 4 keyframes at 100 ms spacing all succeed.
        assert!(throttle.allow_and_record(t0));
        assert!(!throttle.allow_and_record(t0 + Duration::from_millis(80)));
        assert!(throttle.allow_and_record(t0 + Duration::from_millis(100)));
        assert!(throttle.allow_and_record(t0 + Duration::from_millis(200)));
        assert!(throttle.allow_and_record(t0 + Duration::from_millis(300)));

        // Now 4 keyframes have been forced within the last 1000 ms -> storm guard widens to 250 ms.
        assert!(!throttle.allow_and_record(t0 + Duration::from_millis(450)));
        assert!(!throttle.allow_and_record(t0 + Duration::from_millis(549)));
        assert!(throttle.allow_and_record(t0 + Duration::from_millis(550)));

        // Once older entries expire outside the 1000 ms window, normal 100 ms spacing resumes.
        let t_later = t0 + Duration::from_millis(1_400);
        assert!(throttle.allow_and_record(t_later));
        assert!(throttle.allow_and_record(t_later + Duration::from_millis(100)));
    }

    #[test]
    fn macos_encoded_codec_request_uses_auto_when_prefer_hevc_within_4096() {
        assert_eq!(
            select_macos_encoded_codec_request(true, 2560, 1440),
            (None, Codec::Hevc)
        );
        assert_eq!(
            select_macos_encoded_codec_request(true, 4096, 4096),
            (None, Codec::Hevc)
        );
        assert_eq!(
            select_macos_encoded_codec_request(true, 5120, 1440),
            (Some(DirectVideoCodec::Hevc), Codec::Hevc)
        );
        assert_eq!(
            select_macos_encoded_codec_request(false, 5120, 1440),
            (Some(DirectVideoCodec::Hevc), Codec::Hevc)
        );
        assert_eq!(
            select_macos_encoded_codec_request(false, 2560, 1440),
            (Some(DirectVideoCodec::H264), Codec::H264)
        );
        assert_eq!(
            direct_encoder_backend_kind(DirectEncoderKind::VideoToolbox),
            EncoderBackendKind::VideoToolbox
        );
    }

    #[cfg(unix)]
    #[test]
    fn app_resize_does_not_wait_for_another_input_event() {
        use crate::input_pipe::{encode_viewer_input, ViewerInputMessage};
        use std::io::Write;
        use std::os::unix::net::UnixStream;

        let (reader, mut writer) = UnixStream::pair().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let mut reader = std::io::BufReader::new(StoppableFdReader::new(reader, stop.clone()));
        let resize = ViewerInputMessage::AppResize {
            width: 1920,
            height: 800,
            client_ts_us: 17,
        };
        writer
            .write_all(&encode_viewer_input(&resize).unwrap())
            .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let _ = tx.send(read_next_viewer_input(&mut reader));
        });
        let result = rx.recv_timeout(Duration::from_secs(1));
        stop.store(true, Ordering::Release);
        handle.join().unwrap();
        assert_eq!(result.unwrap().unwrap(), Some(resize));
    }

    #[cfg(unix)]
    #[test]
    fn stoppable_fd_reader_unblocks_and_joins_when_pipe_remains_open() {
        use std::os::unix::net::UnixStream;

        let (reader_end, _writer_end) = UnixStream::pair().expect("create unix stream pair");
        let stop_flag = Arc::new(AtomicBool::new(false));
        let mut reader = StoppableFdReader::new(reader_end, Arc::clone(&stop_flag));
        let handle = std::thread::spawn(move || {
            let mut buf = [0u8; 16];
            reader.read(&mut buf)
        });

        std::thread::sleep(Duration::from_millis(40));
        let start = Instant::now();
        stop_flag.store(true, Ordering::Release);
        let res = handle.join().expect("reader thread must join cleanly");
        assert_eq!(res.expect("EOF on stop"), 0);
        assert!(
            start.elapsed() < Duration::from_millis(250),
            "expected fast stop unblock, got {:?}",
            start.elapsed()
        );
    }

    #[tokio::test]
    async fn spawn_host_input_pipeline_exits_blocking_worker_when_aborted() {
        struct SignalOnStopInjector {
            released: Arc<AtomicBool>,
            stopped_tx: Option<std::sync::mpsc::Sender<()>>,
        }

        impl InputInjector for SignalOnStopInjector {
            fn backend_kind(&self) -> InputBackendKind {
                InputBackendKind::Fake
            }
            fn move_pointer_absolute(
                &mut self,
                _x_norm: u16,
                _y_norm: u16,
            ) -> Result<(), InputError> {
                Ok(())
            }
            fn mouse_button(
                &mut self,
                _button: MouseButton,
                _state: ButtonState,
                _x_norm: u16,
                _y_norm: u16,
            ) -> Result<(), InputError> {
                Ok(())
            }
            fn scroll(&mut self, _dx_120: i32, _dy_120: i32) -> Result<(), InputError> {
                Ok(())
            }
            fn key_event(
                &mut self,
                _evdev_code: u16,
                _state: KeyState,
                _modifiers: ModifierFlags,
            ) -> Result<(), InputError> {
                Ok(())
            }
            fn unicode_text(&mut self, _text: &str) -> Result<(), InputError> {
                Ok(())
            }
            fn release_all(&mut self) -> Result<(), InputError> {
                self.released.store(true, Ordering::SeqCst);
                Ok(())
            }
            fn stop(&mut self) {
                if let Some(tx) = self.stopped_tx.take() {
                    let _ = tx.send(());
                }
            }
        }

        let offer = default_negotiation_offer();
        let video = VideoStreamParams {
            width: 320,
            height: 180,
            fps: 30,
            encoder_backend: EncoderBackendKind::Fake,
            hardware_accelerated: false,
        };
        let server = QuicVideoServer::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            HostStreamConfig {
                offer: offer.clone(),
                video,
                network_policy: NetworkPolicy::TailscaleOrLoopback,
            },
        )
        .expect("bind loopback server");
        let addr = server.local_addr().expect("server local_addr");
        let fp = server.fingerprint();

        let connect_fut = ClientVideoSession::connect(
            addr,
            ClientConnectConfig {
                offer,
                preferred_width: 320,
                preferred_height: 180,
                preferred_fps: 30,
                network_policy: NetworkPolicy::TailscaleOrLoopback,
                trust_policy: TrustPolicy::PinnedFingerprint(fp),
                reassembler: FrameReassemblerConfig::default(),
            },
        );
        let (host_res, client_res) = tokio::join!(server.accept_session(), connect_fut);
        let mut host = host_res.expect("accept loopback host session");
        let client = client_res.expect("connect loopback client session");
        let input_rx = host
            .take_input_receiver()
            .expect("host session must expose input receiver");

        let released = Arc::new(AtomicBool::new(false));
        let (stopped_tx, stopped_rx) = std::sync::mpsc::channel();
        let injector = SignalOnStopInjector {
            released: Arc::clone(&released),
            stopped_tx: Some(stopped_tx),
        };
        let (_stop_tx, stop_rx) = watch::channel(false);
        let handle = spawn_host_input_pipeline(
            input_rx,
            Box::new(injector),
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
            stop_rx,
        );

        // Give the blocking injector worker time to park inside `cvar.wait(...)`.
        tokio::time::sleep(Duration::from_millis(30)).await;

        let start = Instant::now();
        handle.abort();
        let _ = handle.await;

        // With `_stop_tx` and `client` still open, ONLY `CloseMailboxOnDrop` can wake
        // `injector_worker` promptly so `release_all()` and `stop()` execute.
        stopped_rx.recv_timeout(Duration::from_millis(500)).expect(
            "aborting input pipeline must wake and stop blocking injector worker within 500ms",
        );
        assert!(released.load(Ordering::SeqCst));
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "blocking worker shutdown took too long: {:?}",
            start.elapsed()
        );

        client.close();
        host.close();
        server.close();
    }

    #[tokio::test]
    async fn shutdown_bg_apps_tasks_waits_for_graceful_cleanup_and_aborts_stragglers() {
        let (tx, rx) = watch::channel(false);
        let cleaned_up = Arc::new(AtomicBool::new(false));
        let cleaned_flag = Arc::clone(&cleaned_up);

        let mut graceful_rx = rx.clone();
        let graceful_task = tokio::spawn(async move {
            let mut opt = Some(graceful_rx);
            wait_for_shutdown(&mut opt).await;
            tokio::time::sleep(Duration::from_millis(25)).await;
            cleaned_flag.store(true, Ordering::SeqCst);
            graceful_rx = opt.expect("shutdown receiver preserved");
            let _ = *graceful_rx.borrow();
        });

        let straggler_task = tokio::spawn(async move {
            std::future::pending::<()>().await;
        });

        let start = Instant::now();
        shutdown_bg_apps_tasks_with_timeout(
            &tx,
            vec![graceful_task, straggler_task],
            None,
            Duration::from_millis(120),
        )
        .await;

        assert!(
            cleaned_up.load(Ordering::SeqCst),
            "graceful task must finish cleanup before abort timeout"
        );
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "shutdown helper must remain bounded on stragglers: {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn macos_app_close_policy_respects_launch_ownership_sessions_windows_and_protected_apps() {
        use crate::apps_cli::{close_app_request, is_close_app_request, TLV_APPS_REQ_CLOSE};

        let tlv = close_app_request();
        assert_eq!(tlv.tag, TLV_APPS_REQ_CLOSE);
        assert!(is_close_app_request(&tlv));
        assert!(!is_close_app_request(&TlvField {
            tag: TLV_APPS_REQ_CLOSE,
            flags: 1,
            value: Vec::new(),
        }));

        // Remotely launched single-window app with explicit X close -> terminate politely.
        assert!(should_terminate_macos_app_on_close(
            true,
            true,
            0,
            1,
            "net.ankiweb.anki"
        ));
        assert!(should_terminate_macos_app_on_close(
            true,
            true,
            0,
            0,
            "net.ankiweb.anki"
        ));

        // Disconnect / network drop (no explicit close) -> never terminate.
        assert!(!should_terminate_macos_app_on_close(
            false,
            true,
            0,
            1,
            "net.ankiweb.anki"
        ));
        // App was already running before remote launch -> never terminate.
        assert!(!should_terminate_macos_app_on_close(
            true,
            false,
            0,
            1,
            "net.ankiweb.anki"
        ));
        // Another Seamless App session still attached to the same PID -> never terminate.
        assert!(!should_terminate_macos_app_on_close(
            true,
            true,
            1,
            1,
            "net.ankiweb.anki"
        ));
        // User opened a sibling document window -> preserve sibling window.
        assert!(!should_terminate_macos_app_on_close(
            true,
            true,
            0,
            2,
            "com.apple.TextEdit"
        ));
        // Protected system / Quickmote apps -> never terminate.
        assert!(!should_terminate_macos_app_on_close(
            true,
            true,
            0,
            1,
            "com.apple.finder"
        ));
        assert!(!should_terminate_macos_app_on_close(
            true,
            true,
            0,
            1,
            "io.quickmote.app"
        ));
        assert!(!should_terminate_macos_app_on_close(true, true, 0, 1, ""));

        let registry = MacOsAppSessionRegistry::default();
        registry.register(555);
        registry.register(555);
        assert_eq!(registry.unregister_and_remaining(555), 1);
        assert_eq!(registry.unregister_and_remaining(555), 0);
        assert_eq!(registry.unregister_and_remaining(555), 0);
    }

    #[tokio::test]
    async fn app_close_envelope_sets_host_close_flag_and_ends_stream_cleanly() {
        let mut offer = default_negotiation_offer();
        offer.max_version = ProtocolVersion::V1_1;
        offer.features = offer.features.union(FeatureFlags::APPS_SESSION);
        let video = VideoStreamParams {
            width: 320,
            height: 180,
            fps: 30,
            encoder_backend: EncoderBackendKind::Fake,
            hardware_accelerated: false,
        };
        let server = QuicVideoServer::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            HostStreamConfig {
                offer: offer.clone(),
                video: video.clone(),
                network_policy: NetworkPolicy::TailscaleOrLoopback,
            },
        )
        .expect("bind loopback server");
        let addr = server.local_addr().expect("server local_addr");
        let fp = server.fingerprint();

        let connect_fut = ClientVideoSession::connect(
            addr,
            ClientConnectConfig {
                offer,
                preferred_width: 320,
                preferred_height: 180,
                preferred_fps: 30,
                network_policy: NetworkPolicy::TailscaleOrLoopback,
                trust_policy: TrustPolicy::PinnedFingerprint(fp),
                reassembler: FrameReassemblerConfig::default(),
            },
        );
        let (host_res, client_res) = tokio::join!(server.accept_session(), connect_fut);
        let host_session = host_res.expect("accept host session");
        let mut client_session = client_res.expect("connect client session");

        let close_flag = Arc::new(AtomicBool::new(false));
        let host_close_flag = Arc::clone(&close_flag);
        let host_task = tokio::spawn(async move {
            let source = Box::new(
                SyntheticFrameSource::new(SyntheticSourceConfig {
                    width: 320,
                    height: 180,
                    fps: 30,
                    pixel_format: CapturePixelFormat::Bgra8,
                    max_frames: Some(1_000),
                    pace_realtime: true,
                })
                .expect("build synthetic source"),
            );
            let enc_cfg = EncoderConfig {
                dimensions: VideoDimensions::new(320, 180).unwrap(),
                fps: 30,
                bitrate_kbps: 1000,
                keyframe_interval: 30,
                input_format: quickmote_media::PixelFormat::Bgra8,
                vaapi_device: None,
            };
            let encoder = build_encoder(EncoderChoice::Fake, enc_cfg).unwrap();
            run_host_stream_with_input_codec(
                host_session,
                source,
                encoder.encoder,
                HostStreamRunParams {
                    video,
                    max_frames: 1_000,
                    warnings: Vec::new(),
                    quality_profile: QualityProfile::Balanced,
                    initial_bitrate_kbps: Some(1000),
                },
                Box::new(FakeInputInjector::new()),
                None,
                Some(host_close_flag),
                None,
            )
            .await
            .unwrap()
        });

        // Receive one frame, then send explicit TLV_APPS_REQ_CLOSE (as X-button does).
        let _ = client_session.recv_next_frame().await.unwrap();
        client_session
            .send_apps_envelope(vec![crate::apps_cli::close_app_request()])
            .await
            .unwrap();
        client_session
            .send_session_end("app window closed")
            .await
            .unwrap();

        let report = tokio::time::timeout(Duration::from_secs(5), host_task)
            .await
            .expect("host must end promptly after TLV_APPS_REQ_CLOSE")
            .unwrap();
        assert!(
            close_flag.load(Ordering::Acquire),
            "explicit TLV_APPS_REQ_CLOSE must set close_app_flag"
        );
        assert!(
            report.warnings.is_empty(),
            "expected zero warnings on clean app window close, got: {:?}",
            report.warnings
        );
        client_session.close();
        server.close();
    }
}
