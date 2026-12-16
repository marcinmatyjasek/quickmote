//! Milestone M2 host streamer, client receiver, and end-to-end QUIC loopback benchmark runners.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use quickmote_capture::{
    default_restore_token_dir, has_persisted_restore_token, CaptureError, CapturePixelFormat,
    CapturedFrame, FrameSource, PortalCursorMode, PortalSourceType, SyntheticFrameSource,
    SyntheticSourceConfig, WaylandBackendPreference, WaylandPortalCaptureConfig,
    WaylandPortalFrameSource,
};
use quickmote_media::{
    probe_ffmpeg_backend_usable, probe_ffmpeg_encoders, ClientVideoMetricsCollector,
    ClientVideoMetricsSummary, Codec, CodecNegotiator, DecoderBackendKind, DecoderConfig,
    DecoderSelectionPolicy, EncodedPacket, EncoderBackendKind, EncoderConfig,
    EncoderSelectionPolicy, FakeVideoDecoder, FakeVideoEncoder, FfmpegH264Decoder,
    FfmpegH264Encoder, FrameDropKind, FrameTimestamps, NegotiatedEncoder, PixelFormat, RawFrame,
    VideoDecoder, VideoDimensions, VideoEncoder,
};
use quickmote_probe::model::Platform;
use quickmote_probe::sanitize::sanitize_text;
use quickmote_protocol::{
    DropReason, FeatureFlags, FrameReassemblerConfig, NegotiationOffer, ProtocolVersion,
};
use quickmote_transport::{
    classify_network_path, ClientConnectConfig, ClientRecvEvent, ClientVideoSession,
    HostControlEvent, HostStreamConfig, HostVideoSession, NetworkPolicy, QuicVideoServer,
    TransportError, TrustPolicy, VideoStreamParams,
};
use tokio::sync::{mpsc, watch};

use crate::cli::{
    ClientCliConfig, DecoderChoice, EncoderChoice, HostCliConfig, HostSourceChoice,
    LoopbackBenchConfig, PortalSourceChoice, RenderSinkChoice, WaylandBackendChoice,
};
use crate::error::M2Error;
use crate::sink::{FrameSink, HeadlessBenchSink, MacOsWindowSink, ViewerTelemetry};

/// JSON schema version emitted by `quickmote-m2` reports.
pub const SCHEMA_VERSION: u32 = 1;

const HOST_PACKET_CHANNEL_CAPACITY: usize = 16;
const HOST_PRE_END_DRAIN_MS: u64 = 30;
const HOST_POST_END_CLOSE_WAIT_MS: u64 = 150;
const TELEMETRY_FRAME_INTERVAL: u64 = 10;
const TELEMETRY_TIME_INTERVAL: Duration = Duration::from_millis(250);

/// Complete session report produced by `quickmote-m2 client` or `quickmote-m2 loopback-bench`.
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

/// Summary report produced by `quickmote-m2 host` after a streaming session completes.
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
    /// Non-fatal warnings recorded during startup or streaming.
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

/// Builds the default M2 protocol negotiation offer supporting H.264, keyframe requests, and
/// diagnostics telemetry.
#[must_use]
pub fn default_negotiation_offer() -> NegotiationOffer {
    NegotiationOffer {
        min_version: ProtocolVersion::CURRENT,
        max_version: ProtocolVersion::CURRENT,
        features: FeatureFlags::VIDEO_H264
            .union(FeatureFlags::KEYFRAME_REQUEST)
            .union(FeatureFlags::DIAGNOSTICS),
        codecs: vec![Codec::H264],
        app_version: env!("CARGO_PKG_VERSION").to_string(),
    }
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

/// Instantiates a client video decoder according to `choice` and stream `dimensions`.
///
/// # Errors
///
/// Returns [`M2Error::Media`] if decoder backend selection or initialization fails.
pub fn build_decoder(
    choice: DecoderChoice,
    dimensions: VideoDimensions,
) -> Result<Box<dyn VideoDecoder>, M2Error> {
    match choice {
        DecoderChoice::Fake => {
            let decoder = FakeVideoDecoder::new(DecoderConfig {
                dimensions,
                output_format: PixelFormat::Bgra8,
                policy: DecoderSelectionPolicy::Manual(DecoderBackendKind::Fake),
            })?;
            Ok(Box::new(decoder))
        }
        DecoderChoice::Auto => {
            let decoder = FfmpegH264Decoder::new(DecoderConfig {
                dimensions,
                output_format: PixelFormat::Bgra8,
                policy: DecoderSelectionPolicy::AutoHardwareFirst,
            })?;
            Ok(Box::new(decoder))
        }
        DecoderChoice::VideoToolbox => {
            let decoder = FfmpegH264Decoder::new(DecoderConfig {
                dimensions,
                output_format: PixelFormat::Bgra8,
                policy: DecoderSelectionPolicy::Manual(DecoderBackendKind::VideoToolbox),
            })?;
            Ok(Box::new(decoder))
        }
        DecoderChoice::Software => {
            let decoder = FfmpegH264Decoder::new(DecoderConfig {
                dimensions,
                output_format: PixelFormat::Bgra8,
                policy: DecoderSelectionPolicy::SoftwareOnly,
            })?;
            Ok(Box::new(decoder))
        }
    }
}

fn build_host_source(
    config: &HostCliConfig,
) -> Result<(Box<dyn FrameSource + Send>, Vec<String>), M2Error> {
    let platform = Platform::current();
    let max_frames = (config.frames > 0).then_some(config.frames);
    let mut warnings = Vec::new();

    match config.source {
        HostSourceChoice::Synthetic => {
            let source = SyntheticFrameSource::new(SyntheticSourceConfig {
                width: config.width,
                height: config.height,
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
                    "capture source `wayland` requires a Linux host; use `--source synthetic` or `--source auto`"
                        .to_string(),
                ));
            }
            let live = connect_wayland_source(config, max_frames, !config.unattended)?;
            Ok((Box::new(live), warnings))
        }
        HostSourceChoice::Auto => {
            if platform != Platform::Linux {
                warnings.push(format!(
                    "Live Wayland desktop capture is unavailable on `{}`; selected synthetic frame source.",
                    platform.as_str()
                ));
                let source = SyntheticFrameSource::new(SyntheticSourceConfig {
                    width: config.width,
                    height: config.height,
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
                            width: config.width,
                            height: config.height,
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
    let capture_config = WaylandPortalCaptureConfig {
        width: config.width,
        height: config.height,
        fps: config.fps,
        pixel_format: CapturePixelFormat::Bgra8,
        max_frames,
        profile: config.profile.clone(),
        token_store_dir,
        source_types,
        cursor_mode: PortalCursorMode::Embedded,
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

/// Runs a live host capture -> encode -> QUIC datagram streaming session while concurrently
/// servicing client control messages (`Ping`, `KeyframeRequest`, `SessionEnd`).
///
/// Capture and encoding execute on a dedicated blocking thread (`tokio::task::spawn_blocking`)
/// connected via a bounded channel so the async QUIC transport and control stream stay responsive.
///
/// # Errors
///
/// Returns [`M2Error`] if capture, encoding, or QUIC transport fails unexpectedly.
pub async fn run_host_stream(
    mut session: HostVideoSession,
    mut source: Box<dyn FrameSource + Send>,
    mut encoder: Box<dyn VideoEncoder + Send>,
    video: VideoStreamParams,
    max_frames: u64,
    warnings: Vec<String>,
    mut shutdown: Option<watch::Receiver<bool>>,
) -> Result<HostRunReport, M2Error> {
    let protocol_version = session.negotiated().version.to_string();
    let codec = session.negotiated().codec.as_str().to_string();

    let (tx, mut rx) =
        mpsc::channel::<Result<EncodedPacket, M2Error>>(HOST_PACKET_CHANNEL_CAPACITY);
    let stop_flag = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop_flag);

    let worker = tokio::task::spawn_blocking(move || {
        let mut captured_count = 0u64;
        while !worker_stop.load(Ordering::Relaxed)
            && (max_frames == 0 || captured_count < max_frames)
        {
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

    let mut frames_sent = 0u64;
    let mut datagrams_sent = 0u64;
    let mut keyframe_requests_handled = 0u64;
    let mut client_ended = false;
    let mut worker_error: Option<M2Error> = None;

    loop {
        tokio::select! {
            maybe_pkt = rx.recv() => {
                match maybe_pkt {
                    Some(Ok(packet)) => {
                        match session.send_video_packet(&packet) {
                            Ok(dgrams) => {
                                frames_sent = frames_sent.saturating_add(1);
                                datagrams_sent = datagrams_sent.saturating_add(dgrams as u64);
                            }
                            Err(_) => {
                                client_ended = true;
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
            ctrl = session.handle_control_once() => {
                match ctrl {
                    Ok(HostControlEvent::PingReplied { .. } | HostControlEvent::Other(_)) => {}
                    Ok(HostControlEvent::KeyframeRequested { .. }) => {
                        keyframe_requests_handled = keyframe_requests_handled.saturating_add(1);
                    }
                    Ok(HostControlEvent::SessionEnded { .. })
                    | Err(TransportError::SessionEnded(_) | TransportError::ControlStream(_)) => {
                        client_ended = true;
                        stop_flag.store(true, Ordering::Relaxed);
                        break;
                    }
                    Err(_) => {
                        client_ended = true;
                        stop_flag.store(true, Ordering::Relaxed);
                        break;
                    }
                }
            }
            () = wait_for_shutdown(&mut shutdown) => {
                stop_flag.store(true, Ordering::Relaxed);
                break;
            }
        }
    }

    stop_flag.store(true, Ordering::Relaxed);
    drop(rx);
    let _ = worker.await;

    if let Some(err) = worker_error {
        let _ = session.send_session_end("host pipeline error").await;
        session.close();
        return Err(err);
    }

    if !client_ended {
        // Allow trailing unreliable video datagrams to arrive before sending reliable SessionEnd.
        let drain_deadline =
            tokio::time::Instant::now() + Duration::from_millis(HOST_PRE_END_DRAIN_MS);
        loop {
            tokio::select! {
                () = tokio::time::sleep_until(drain_deadline) => break,
                ctrl = session.handle_control_once() => {
                    match ctrl {
                        Ok(HostControlEvent::PingReplied { .. } | HostControlEvent::Other(_)) => {}
                        Ok(HostControlEvent::KeyframeRequested { .. }) => {
                            keyframe_requests_handled = keyframe_requests_handled.saturating_add(1);
                        }
                        Ok(HostControlEvent::SessionEnded { .. }) | Err(_) => {
                            client_ended = true;
                            break;
                        }
                    }
                }
            }
        }
    }

    if !client_ended {
        let _ = session.send_session_end("stream complete").await;
        let close_deadline =
            tokio::time::Instant::now() + Duration::from_millis(HOST_POST_END_CLOSE_WAIT_MS);
        loop {
            tokio::select! {
                () = tokio::time::sleep_until(close_deadline) => break,
                ctrl = session.handle_control_once() => {
                    match ctrl {
                        Ok(HostControlEvent::PingReplied { .. } | HostControlEvent::Other(_)) => {}
                        Ok(HostControlEvent::KeyframeRequested { .. }) => {
                            keyframe_requests_handled = keyframe_requests_handled.saturating_add(1);
                        }
                        Ok(HostControlEvent::SessionEnded { .. }) | Err(_) => break,
                    }
                }
            }
        }
    }

    let rtt_ms = session.rtt().as_secs_f64() * 1000.0;
    session.close();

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
        keyframe_requests_handled,
        rtt_ms,
        warnings,
    })
}

/// Runs a live client QUIC receive -> H.264 decode -> presentation sink loop, flushing trailing
/// decoded frames at stream end and returning an aggregated [`M2SessionReport`].
///
/// # Errors
///
/// Returns [`M2Error`] if QUIC transport, decoding, or frame sink presentation fails.
pub async fn run_client_stream(
    mut session: ClientVideoSession,
    mut decoder: Box<dyn VideoDecoder>,
    mut sink: Box<dyn FrameSink>,
    mode: &str,
    max_frames: u64,
    warnings: Vec<String>,
    mut shutdown: Option<watch::Receiver<bool>>,
) -> Result<M2SessionReport, M2Error> {
    let protocol_version = session.negotiated().version.to_string();
    let codec = session.negotiated().codec;
    let video_params = session.video_params().clone();
    let network_path = classify_network_path(session.remote_addr(), None);
    let decoder_backend = decoder.backend();
    let decoder_hardware_accelerated = decoder.is_hardware();
    let render_sink = sink.name().to_string();

    let started = Instant::now();
    let mut metrics = ClientVideoMetricsCollector::new();
    let mut rendered_count = 0u64;
    let mut last_telemetry_at = Instant::now();
    let mut published_any_telemetry = false;

    // Sample control-stream RTT once up front; fall back cleanly to Quinn's smoothed handshake RTT.
    if let Ok(Ok(rtt_dur)) =
        tokio::time::timeout(Duration::from_millis(500), session.ping_rtt(1)).await
    {
        let rtt_us = u64::try_from(rtt_dur.as_micros())
            .unwrap_or(u64::MAX)
            .max(1);
        metrics.record_rtt_us(rtt_us);
    } else {
        let rtt_us = u64::try_from(session.rtt().as_micros()).unwrap_or(u64::MAX);
        if rtt_us > 0 {
            metrics.record_rtt_us(rtt_us);
        }
    }

    loop {
        tokio::select! {
            event_res = session.recv_next_frame() => {
                match event_res? {
                    ClientRecvEvent::Frame {
                        frame,
                        datagrams_received,
                        bytes_received,
                        dropped,
                        keyframe_requested,
                    } => {
                        if datagrams_received > 0 {
                            metrics.record_datagram(bytes_received);
                            for _ in 1..datagrams_received {
                                metrics.record_datagram(0);
                            }
                        }
                        for (_seq, reason) in dropped {
                            match reason {
                                DropReason::IncompleteFrame => {
                                    metrics.record_frame_dropped(FrameDropKind::NetworkIncomplete);
                                }
                                DropReason::AwaitingKeyframe | DropReason::StaleGopJump => {
                                    metrics.record_frame_dropped(FrameDropKind::DependencySkip);
                                }
                                DropReason::DuplicateOrLate => {}
                            }
                        }
                        if keyframe_requested {
                            metrics.record_keyframe_request();
                        }
                        metrics.record_frame_received();

                        let rtt_us = u64::try_from(session.rtt().as_micros()).unwrap_or(u64::MAX);
                        if rtt_us > 0 {
                            metrics.record_rtt_us(rtt_us);
                        }

                        let packet = frame.into_encoded_packet(codec, video_params.encoder_backend);
                        let decoded_frames = decoder.decode(&packet)?;
                        for decoded in decoded_frames {
                            if max_frames > 0 && rendered_count >= max_frames {
                                break;
                            }
                            metrics.record_frame_decoded(&decoded);
                            let render_dur = sink.present(&decoded)?;
                            let render_us = u64::try_from(render_dur.as_micros()).unwrap_or(u64::MAX);
                            metrics.record_frame_rendered(render_us);
                            rendered_count = rendered_count.saturating_add(1);

                            if !published_any_telemetry
                                || rendered_count.is_multiple_of(TELEMETRY_FRAME_INTERVAL)
                                || last_telemetry_at.elapsed() >= TELEMETRY_TIME_INTERVAL
                            {
                                let elapsed_us =
                                    u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
                                let summary = metrics.summarize(elapsed_us);
                                let telemetry = build_viewer_telemetry(
                                    &video_params,
                                    codec,
                                    decoder_backend,
                                    network_path.as_str(),
                                    &summary,
                                    "Streaming",
                                );
                                sink.publish_telemetry(&telemetry)?;
                                published_any_telemetry = true;
                                last_telemetry_at = Instant::now();
                            }
                        }

                        if max_frames > 0 && rendered_count >= max_frames {
                            let _ = session.send_session_end("max frames reached").await;
                            break;
                        }
                    }
                    ClientRecvEvent::Ended { .. } => break,
                }
            }
            () = wait_for_shutdown(&mut shutdown) => {
                let _ = session.send_session_end("client interrupted").await;
                break;
            }
        }
    }

    let trailing = decoder.flush()?;
    for decoded in trailing {
        if max_frames > 0 && rendered_count >= max_frames {
            break;
        }
        metrics.record_frame_decoded(&decoded);
        let render_dur = sink.present(&decoded)?;
        let render_us = u64::try_from(render_dur.as_micros()).unwrap_or(u64::MAX);
        metrics.record_frame_rendered(render_us);
        rendered_count = rendered_count.saturating_add(1);
    }

    let elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    let summary = metrics.summarize(elapsed_us);
    let final_telemetry = build_viewer_telemetry(
        &video_params,
        codec,
        decoder_backend,
        network_path.as_str(),
        &summary,
        "Stream ended",
    );
    let _ = sink.publish_telemetry(&final_telemetry);
    sink.finish()?;
    session.close();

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
        network_path: network_path.as_str().to_string(),
        render_sink,
        metrics: summary,
        warnings,
    })
}

fn build_viewer_telemetry(
    video: &VideoStreamParams,
    codec: Codec,
    decoder_backend: DecoderBackendKind,
    network_path: &str,
    summary: &ClientVideoMetricsSummary,
    status_text: &str,
) -> ViewerTelemetry {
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
    let source = SyntheticFrameSource::new(SyntheticSourceConfig {
        width: config.width,
        height: config.height,
        fps: config.fps,
        pixel_format: CapturePixelFormat::Bgra8,
        max_frames: Some(config.frames),
        pace_realtime: config.pace_realtime,
    })?;

    let enc_config = EncoderConfig {
        dimensions,
        fps: config.fps,
        bitrate_kbps: config.bitrate_kbps,
        keyframe_interval: config.fps.max(1),
        input_format: PixelFormat::Bgra8,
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
    let offer = default_negotiation_offer();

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
    let decoder = build_decoder(config.decoder, decoder_dims)?;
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

/// Executes the `quickmote-m2 host` CLI workflow: binds [`QuicVideoServer`], prints a sanitized
/// startup banner to `stderr` (listening port and TLS SHA-256 fingerprint), accepts one client
/// session, streams video frames, and returns a [`HostRunReport`].
///
/// # Errors
///
/// Returns [`M2Error`] if capture, encoder setup, bind policy validation, or QUIC streaming fails.
pub async fn run_host_cli(
    config: &HostCliConfig,
    mut shutdown: Option<watch::Receiver<bool>>,
) -> Result<HostRunReport, M2Error> {
    let dimensions = VideoDimensions::new(config.width, config.height)?;
    let (source, mut warnings) = build_host_source(config)?;

    let enc_config = EncoderConfig {
        dimensions,
        fps: config.fps,
        bitrate_kbps: config.bitrate_kbps,
        keyframe_interval: config.fps.max(1),
        input_format: PixelFormat::Bgra8,
        vaapi_device: None,
    };
    let BuiltEncoder {
        encoder,
        negotiated: negotiated_encoder,
        warnings: enc_warnings,
    } = build_encoder(config.encoder, enc_config)?;
    warnings.extend(enc_warnings);

    let video_params = VideoStreamParams {
        width: config.width,
        height: config.height,
        fps: config.fps,
        encoder_backend: negotiated_encoder.backend,
        hardware_accelerated: negotiated_encoder.backend.is_hardware(),
    };
    let network_policy = if config.allow_loopback {
        NetworkPolicy::TailscaleOrLoopback
    } else {
        NetworkPolicy::TailscaleOnly
    };

    let server = QuicVideoServer::bind(
        config.bind,
        HostStreamConfig {
            offer: default_negotiation_offer(),
            video: video_params.clone(),
            network_policy,
        },
    )?;

    let bound_port = server.local_addr()?.port();
    let fingerprint = server.fingerprint();
    eprintln!("Quickmote M2 host ready");
    eprintln!("Listening on port {bound_port} (policy={network_policy})");
    eprintln!("TLS SHA-256 fingerprint: {fingerprint}");

    let accept_res = tokio::select! {
        res = server.accept_session() => Some(res),
        () = wait_for_shutdown(&mut shutdown) => None,
    };

    let Some(session_res) = accept_res else {
        server.close();
        return Err(M2Error::Transport(TransportError::SessionEnded(
            "host interrupted before a client connected".to_string(),
        )));
    };
    let session = session_res?;

    let report = run_host_stream(
        session,
        source,
        encoder,
        video_params,
        config.frames,
        warnings,
        shutdown,
    )
    .await;

    server.close();
    report
}

/// Executes the `quickmote-m2 client` CLI workflow: connects to the configured QUIC host,
/// initializes the selected decoder and presentation sink (`headless` or `macos-window`),
/// streams and renders video frames, and returns an [`M2SessionReport`].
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

    let session = ClientVideoSession::connect(
        config.connect,
        ClientConnectConfig {
            offer: default_negotiation_offer(),
            preferred_width: 1280,
            preferred_height: 720,
            preferred_fps: 60,
            network_policy,
            trust_policy,
            reassembler: FrameReassemblerConfig::default(),
        },
    )
    .await?;

    let dims = VideoDimensions::new(session.video_params().width, session.video_params().height)?;
    let decoder = build_decoder(config.decoder, dims)?;
    let sink: Box<dyn FrameSink> = match config.render {
        RenderSinkChoice::Headless => Box::new(HeadlessBenchSink::new()),
        RenderSinkChoice::MacOsWindow => Box::new(MacOsWindowSink::spawn(
            config.viewer_bin.as_deref(),
            config.lang.as_str(),
        )?),
    };

    run_client_stream(
        session,
        decoder,
        sink,
        "client",
        config.max_frames,
        Vec::new(),
        shutdown,
    )
    .await
}
