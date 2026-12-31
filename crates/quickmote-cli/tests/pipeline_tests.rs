use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use quickmote_capture::{
    CapturePixelFormat, FrameSource, SyntheticFrameSource, SyntheticSourceConfig,
};
use quickmote_input::{sample_bgra_region, PixelRegion};
use quickmote_media::{
    Codec, DecodedFrame, DecoderBackendKind, DecoderConfig, DecoderSelectionPolicy,
    EncoderBackendKind, EncoderConfig, FakeVideoDecoder, FakeVideoEncoder, PixelFormat,
    VideoDimensions,
};
use quickmote_protocol::{FeatureFlags, FrameReassemblerConfig, NegotiationOffer, ProtocolVersion};
use quickmote_transport::{
    ClientConnectConfig, ClientVideoSession, HostStreamConfig, NetworkPolicy, QuicVideoServer,
    TrustPolicy, VideoStreamParams,
};

use quickmote_cli::cli::{
    ClickLatencyBenchConfig, DecoderChoice, EncoderChoice, LoopbackBenchConfig, OutputFormat,
    RenderSinkChoice,
};
use quickmote_cli::error::M2Error;
use quickmote_cli::runner::{
    direct_encoded_gop_size, host_keyframe_interval, parse_tailscale_peer_direct,
    preferred_wayland_capture_format,
    resolve_network_path_label, run_click_latency_bench, run_client_passthrough_stream,
    run_client_stream, run_host_stream, run_loopback_bench, should_use_native_h264_passthrough,
    ReactiveClickFrameSource, SCHEMA_VERSION,
};
use quickmote_cli::sink::{
    FrameSink, PipeViewerSink, ViewerTelemetry, PIPE_MAGIC_END_OF_STREAM, PIPE_MAGIC_FRAME,
    PIPE_MAGIC_H264,
};

fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok_and(|out| out.status.success())
}

#[tokio::test]
async fn deterministic_fake_loopback_streams_all_15_frames_with_zero_drops() {
    let config = LoopbackBenchConfig {
        width: 320,
        height: 180,
        fps: 60,
        bitrate_kbps: 2000,
        frames: 15,
        encoder: EncoderChoice::Fake,
        decoder: DecoderChoice::Fake,
        pace_realtime: false,
        output_format: OutputFormat::Json,
    };

    let report = run_loopback_bench(&config)
        .await
        .expect("fake loopback benchmark must succeed");

    assert_eq!(report.schema_version, SCHEMA_VERSION);
    assert_eq!(report.mode, "loopback-bench");
    assert_eq!(report.protocol_version, "1.0");
    assert_eq!(report.codec, "h264");
    assert_eq!(report.encoder_backend, "fake");
    assert!(!report.encoder_hardware_accelerated);
    assert_eq!(report.decoder_backend, "fake");
    assert!(!report.decoder_hardware_accelerated);
    assert_eq!(report.width, 320);
    assert_eq!(report.height, 180);
    assert_eq!(report.target_fps, 60);
    assert_eq!(report.network_path, "loopback");
    assert_eq!(report.render_sink, "headless");

    assert_eq!(report.metrics.frames_received, 15);
    assert_eq!(report.metrics.frames_decoded, 15);
    assert_eq!(report.metrics.frames_rendered, 15);
    assert_eq!(report.metrics.frames_dropped_total, 0);
    assert!(report.metrics.datagrams_received >= 15);
    assert!(report.metrics.total_bytes_received > 0);
    assert!(report.metrics.rtt_ms.count >= 1);
}

#[tokio::test]
async fn live_ffmpeg_h264_quic_loopback_decodes_and_renders_frames() {
    if !ffmpeg_available() {
        return;
    }

    let config = LoopbackBenchConfig {
        width: 320,
        height: 180,
        fps: 30,
        bitrate_kbps: 1500,
        frames: 12,
        encoder: EncoderChoice::X264,
        decoder: DecoderChoice::Auto,
        pace_realtime: false,
        output_format: OutputFormat::Json,
    };

    let report = run_loopback_bench(&config)
        .await
        .expect("live FFmpeg H.264 QUIC loopback must succeed");

    assert_eq!(report.schema_version, SCHEMA_VERSION);
    assert_eq!(report.protocol_version, "1.0");
    assert_eq!(report.codec, "h264");
    assert_eq!(report.encoder_backend, "software-x264");
    assert_eq!(report.network_path, "loopback");
    assert_eq!(report.render_sink, "headless");
    assert!(
        report.metrics.frames_rendered >= 10,
        "expected >= 10 rendered frames from 12 encoded H.264 frames, got {}",
        report.metrics.frames_rendered
    );
    assert_eq!(report.metrics.frames_dropped_total, 0);
    assert!(report.metrics.decode_ms.count >= 10);
    assert!(report.metrics.decode_ms.max_ms > 0.0);
    assert!(report.metrics.render_ms.count >= 10);
    assert!(report.metrics.rtt_ms.count >= 1);
}

#[tokio::test]
async fn host_and_client_stream_pipe_sink_end_to_end_over_quic() {
    let dimensions = VideoDimensions::new(160, 90).expect("valid dimensions");
    let offer = NegotiationOffer {
        min_version: ProtocolVersion::CURRENT,
        max_version: ProtocolVersion::CURRENT,
        features: FeatureFlags::VIDEO_H264
            .union(FeatureFlags::KEYFRAME_REQUEST)
            .union(FeatureFlags::DIAGNOSTICS),
        codecs: vec![Codec::H264],
        app_version: env!("CARGO_PKG_VERSION").to_string(),
    };
    let video = VideoStreamParams {
        width: 160,
        height: 90,
        fps: 60,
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
    let addr = server.local_addr().expect("server local addr");
    let fingerprint = server.fingerprint();

    let source = SyntheticFrameSource::new(SyntheticSourceConfig {
        width: 160,
        height: 90,
        fps: 60,
        pixel_format: CapturePixelFormat::Bgra8,
        max_frames: Some(5),
        pace_realtime: false,
    })
    .expect("synthetic source");
    let encoder = FakeVideoEncoder::new(EncoderConfig {
        dimensions,
        fps: 60,
        bitrate_kbps: 1000,
        keyframe_interval: 30,
        input_format: PixelFormat::Bgra8,
        vaapi_device: None,
    })
    .expect("fake encoder");

    let decoder = FakeVideoDecoder::new(DecoderConfig {
        dimensions,
        output_format: PixelFormat::Bgra8,
        policy: DecoderSelectionPolicy::Manual(quickmote_media::DecoderBackendKind::Fake),
    })
    .expect("fake decoder");

    let (host_session, client_session) = tokio::try_join!(
        server.accept_session(),
        ClientVideoSession::connect(
            addr,
            ClientConnectConfig {
                offer,
                preferred_width: 160,
                preferred_height: 90,
                preferred_fps: 60,
                network_policy: NetworkPolicy::TailscaleOrLoopback,
                trust_policy: TrustPolicy::PinnedFingerprint(fingerprint),
                reassembler: FrameReassemblerConfig::default(),
            }
        )
    )
    .expect("handshake succeeds");

    let shared_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let writer = SharedVecWriter(shared_buf.clone());
    let sink = PipeViewerSink::new(writer);

    let (host_report, client_report) = tokio::try_join!(
        run_host_stream(
            host_session,
            Box::new(source),
            Box::new(encoder),
            video,
            5,
            Vec::new(),
            None,
        ),
        run_client_stream(
            client_session,
            Box::new(decoder),
            Box::new(sink),
            "client",
            0,
            Vec::new(),
            None,
        )
    )
    .expect("end-to-end host/client stream succeeds");

    server.close();

    assert_eq!(host_report.frames_sent, 5);
    assert!(host_report.datagrams_sent >= 5);
    assert_eq!(client_report.metrics.frames_rendered, 5);
    assert_eq!(client_report.render_sink, "pipe-viewer");

    let wire = shared_buf.lock().expect("lock buffer");
    assert!(wire.starts_with(PIPE_MAGIC_FRAME));
    assert!(wire.ends_with(&[
        PIPE_MAGIC_END_OF_STREAM[0],
        PIPE_MAGIC_END_OF_STREAM[1],
        PIPE_MAGIC_END_OF_STREAM[2],
        PIPE_MAGIC_END_OF_STREAM[3],
        0,
        0,
        0,
        0,
    ]));
}

struct SharedVecWriter(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for SharedVecWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut guard = self
            .0
            .lock()
            .map_err(|_| std::io::Error::other("buffer mutex poisoned"))?;
        guard.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct SlowBenchSink {
    startup_delay: Duration,
    delay: Duration,
    presented: u64,
    finished: bool,
}

impl SlowBenchSink {
    fn new(delay: Duration, startup_delay: Duration) -> Self {
        Self {
            startup_delay,
            delay,
            presented: 0,
            finished: false,
        }
    }
}

impl FrameSink for SlowBenchSink {
    fn name(&self) -> &'static str {
        "slow-test-sink"
    }

    fn present(&mut self, frame: &DecodedFrame) -> Result<Duration, M2Error> {
        frame.validate()?;
        if self.presented == 0 {
            std::thread::sleep(self.startup_delay);
        }
        std::thread::sleep(self.delay);
        self.presented = self.presented.saturating_add(1);
        Ok(self.delay)
    }

    fn publish_telemetry(&mut self, _telemetry: &ViewerTelemetry) -> Result<(), M2Error> {
        Ok(())
    }

    fn finish(&mut self) -> Result<(), M2Error> {
        self.finished = true;
        Ok(())
    }
}

#[test]
fn native_h264_passthrough_selection_matrix() {
    // Only macOS + MacOsWindow + (Auto | VideoToolbox) enables native QM2H passthrough.
    assert!(should_use_native_h264_passthrough(
        RenderSinkChoice::MacOsWindow,
        DecoderChoice::Auto,
        true
    ));
    assert!(should_use_native_h264_passthrough(
        RenderSinkChoice::MacOsWindow,
        DecoderChoice::VideoToolbox,
        true
    ));
    assert!(should_use_native_h264_passthrough(
        RenderSinkChoice::StdioPipe,
        DecoderChoice::Auto,
        true
    ));
    assert!(should_use_native_h264_passthrough(
        RenderSinkChoice::StdioPipe,
        DecoderChoice::VideoToolbox,
        true
    ));
    assert!(!should_use_native_h264_passthrough(
        RenderSinkChoice::StdioPipe,
        DecoderChoice::Auto,
        false
    ));

    // Software, Fake, Headless, or non-macOS must NOT bypass the client decoder.
    assert!(!should_use_native_h264_passthrough(
        RenderSinkChoice::MacOsWindow,
        DecoderChoice::Software,
        true
    ));
    assert!(!should_use_native_h264_passthrough(
        RenderSinkChoice::MacOsWindow,
        DecoderChoice::Fake,
        true
    ));
    assert!(!should_use_native_h264_passthrough(
        RenderSinkChoice::Headless,
        DecoderChoice::Auto,
        true
    ));
    assert!(!should_use_native_h264_passthrough(
        RenderSinkChoice::Headless,
        DecoderChoice::VideoToolbox,
        true
    ));
    assert!(!should_use_native_h264_passthrough(
        RenderSinkChoice::MacOsWindow,
        DecoderChoice::Auto,
        false
    ));
    assert!(!should_use_native_h264_passthrough(
        RenderSinkChoice::MacOsWindow,
        DecoderChoice::VideoToolbox,
        false
    ));
}

#[test]
fn host_keyframe_interval_caps_at_60_frames() {
    assert_eq!(host_keyframe_interval(0), 1);
    assert_eq!(host_keyframe_interval(1), 1);
    assert_eq!(host_keyframe_interval(24), 24);
    assert_eq!(host_keyframe_interval(30), 30);
    assert_eq!(host_keyframe_interval(60), 60);
    assert_eq!(host_keyframe_interval(120), 60);
}

#[test]
fn direct_encoded_gop_size_uses_ten_seconds_live_and_two_seconds_bounded() {
    // Live sessions use a 10-second periodic GOP (clamped 300..=600) to avoid 2-second IDR hitches.
    assert_eq!(direct_encoded_gop_size(30, false), 300);
    assert_eq!(direct_encoded_gop_size(60, false), 600);
    assert_eq!(direct_encoded_gop_size(120, false), 600);
    assert_eq!(direct_encoded_gop_size(10, false), 300);

    // Bounded test/benchmark runs preserve a compact 2-second GOP (clamped 60..=180).
    assert_eq!(direct_encoded_gop_size(30, true), 60);
    assert_eq!(direct_encoded_gop_size(60, true), 120);
    assert_eq!(direct_encoded_gop_size(120, true), 180);
}

#[test]
fn preferred_wayland_capture_format_selects_nv12_for_even_dimensions() {
    assert_eq!(
        preferred_wayland_capture_format(1920, 1200),
        CapturePixelFormat::Nv12
    );
    assert_eq!(
        preferred_wayland_capture_format(1280, 720),
        CapturePixelFormat::Nv12
    );
    assert_eq!(
        preferred_wayland_capture_format(1921, 1080),
        CapturePixelFormat::Bgra8
    );
    assert_eq!(
        preferred_wayland_capture_format(1280, 721),
        CapturePixelFormat::Bgra8
    );
}

#[test]
fn network_path_classification_resolves_loopback_tailscale_direct_relayed_and_fallback() {
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4433);
    assert_eq!(resolve_network_path_label(loopback, None), "loopback");
    assert_eq!(resolve_network_path_label(loopback, Some(true)), "loopback");

    let ts_ip = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 42));
    let ts_addr = SocketAddr::new(ts_ip, 4433);
    assert_eq!(
        resolve_network_path_label(ts_addr, Some(true)),
        "tailscale-direct"
    );
    assert_eq!(
        resolve_network_path_label(ts_addr, Some(false)),
        "tailscale-relayed"
    );
    assert_eq!(resolve_network_path_label(ts_addr, None), "tailscale");

    let other_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), 4433);
    assert_eq!(resolve_network_path_label(other_addr, None), "unknown");

    // Verify JSON parser extracts direct vs relayed state for the exact remote peer IP.
    let direct_json = format!(
        r#"{{"BackendState":"Running","Peer":{{"node1":{{"TailscaleIPs":["{ts_ip}"],"CurAddr":"198.51.100.10:41641","Relay":"fra"}}}}}}"#
    );
    assert_eq!(parse_tailscale_peer_direct(&direct_json, ts_ip), Some(true));

    let relayed_json = format!(
        r#"{{"BackendState":"Running","Peer":{{"node1":{{"TailscaleIPs":["{ts_ip}"],"CurAddr":"","Relay":"fra"}}}}}}"#
    );
    assert_eq!(
        parse_tailscale_peer_direct(&relayed_json, ts_ip),
        Some(false)
    );

    let neither_json = format!(
        r#"{{"BackendState":"Running","Peer":{{"node1":{{"TailscaleIPs":["{ts_ip}"],"CurAddr":"","Relay":""}}}}}}"#
    );
    assert_eq!(parse_tailscale_peer_direct(&neither_json, ts_ip), None);

    let stopped_json = format!(
        r#"{{"BackendState":"Stopped","Peer":{{"node1":{{"TailscaleIPs":["{ts_ip}"],"CurAddr":"198.51.100.10:41641"}}}}}}"#
    );
    assert_eq!(parse_tailscale_peer_direct(&stopped_json, ts_ip), None);

    let other_ip = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 99));
    assert_eq!(parse_tailscale_peer_direct(&direct_json, other_ip), None);
}

#[tokio::test]
async fn client_passthrough_stream_emits_qm2h_without_decoding_over_quic() {
    let dimensions = VideoDimensions::new(320, 180).expect("valid dimensions");
    let offer = NegotiationOffer {
        min_version: ProtocolVersion::CURRENT,
        max_version: ProtocolVersion::CURRENT,
        features: FeatureFlags::VIDEO_H264
            .union(FeatureFlags::KEYFRAME_REQUEST)
            .union(FeatureFlags::DIAGNOSTICS),
        codecs: vec![Codec::H264],
        app_version: env!("CARGO_PKG_VERSION").to_string(),
    };
    let video = VideoStreamParams {
        width: 320,
        height: 180,
        fps: 60,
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
    let addr = server.local_addr().expect("server local addr");
    let fingerprint = server.fingerprint();

    let source = SyntheticFrameSource::new(SyntheticSourceConfig {
        width: 320,
        height: 180,
        fps: 60,
        pixel_format: CapturePixelFormat::Bgra8,
        max_frames: Some(6),
        pace_realtime: false,
    })
    .expect("synthetic source");
    let encoder = FakeVideoEncoder::new(EncoderConfig {
        dimensions,
        fps: 60,
        bitrate_kbps: 2000,
        keyframe_interval: 30,
        input_format: PixelFormat::Bgra8,
        vaapi_device: None,
    })
    .expect("fake encoder");

    let (host_session, client_session) = tokio::try_join!(
        server.accept_session(),
        ClientVideoSession::connect(
            addr,
            ClientConnectConfig {
                offer,
                preferred_width: 320,
                preferred_height: 180,
                preferred_fps: 60,
                network_policy: NetworkPolicy::TailscaleOrLoopback,
                trust_policy: TrustPolicy::PinnedFingerprint(fingerprint),
                reassembler: FrameReassemblerConfig::default(),
            }
        )
    )
    .expect("handshake succeeds");

    let shared_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let sink = PipeViewerSink::new(SharedVecWriter(shared_buf.clone()));

    let (host_report, client_report) = tokio::try_join!(
        run_host_stream(
            host_session,
            Box::new(source),
            Box::new(encoder),
            video,
            6,
            Vec::new(),
            None,
        ),
        run_client_passthrough_stream(
            client_session,
            Box::new(sink),
            DecoderBackendKind::VideoToolbox,
            "client",
            0,
            Vec::new(),
            None,
        )
    )
    .expect("passthrough stream succeeds");

    server.close();

    assert_eq!(host_report.frames_sent, 6);
    assert_eq!(client_report.decoder_backend, "videotoolbox");
    assert!(client_report.decoder_hardware_accelerated);
    assert_eq!(client_report.metrics.frames_received, 6);
    assert_eq!(client_report.metrics.frames_decoded, 6);
    assert_eq!(client_report.metrics.frames_rendered, 6);
    assert_eq!(client_report.metrics.frames_dropped_total, 0);
    assert!(client_report.metrics.keyframes_decoded >= 1);

    let wire = shared_buf.lock().expect("lock buffer");
    assert!(wire.starts_with(PIPE_MAGIC_H264));
    assert!(String::from_utf8_lossy(&wire).contains(r#""source_pause_count_100ms":0"#));
    assert!(wire.ends_with(&[
        PIPE_MAGIC_END_OF_STREAM[0],
        PIPE_MAGIC_END_OF_STREAM[1],
        PIPE_MAGIC_END_OF_STREAM[2],
        PIPE_MAGIC_END_OF_STREAM[3],
        0,
        0,
        0,
        0,
    ]));
}

async fn stream_unpaced_burst(
    total_frames: u64,
    sink_delay: Duration,
    startup_delay: Duration,
) -> quickmote_cli::M2SessionReport {
    let dimensions = VideoDimensions::new(160, 90).expect("valid dimensions");
    let offer = NegotiationOffer {
        min_version: ProtocolVersion::CURRENT,
        max_version: ProtocolVersion::CURRENT,
        features: FeatureFlags::VIDEO_H264
            .union(FeatureFlags::KEYFRAME_REQUEST)
            .union(FeatureFlags::DIAGNOSTICS),
        codecs: vec![Codec::H264],
        app_version: env!("CARGO_PKG_VERSION").to_string(),
    };
    let video = VideoStreamParams {
        width: 160,
        height: 90,
        fps: 60,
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
    let addr = server.local_addr().expect("server local addr");
    let fingerprint = server.fingerprint();

    let source = SyntheticFrameSource::new(SyntheticSourceConfig {
        width: 160,
        height: 90,
        fps: 60,
        pixel_format: CapturePixelFormat::Bgra8,
        max_frames: Some(total_frames),
        pace_realtime: false,
    })
    .expect("synthetic source");
    let encoder = FakeVideoEncoder::new(EncoderConfig {
        dimensions,
        fps: 60,
        bitrate_kbps: 1000,
        keyframe_interval: 30,
        input_format: PixelFormat::Bgra8,
        vaapi_device: None,
    })
    .expect("fake encoder");
    let decoder = FakeVideoDecoder::new(DecoderConfig {
        dimensions,
        output_format: PixelFormat::Bgra8,
        policy: DecoderSelectionPolicy::Manual(DecoderBackendKind::Fake),
    })
    .expect("fake decoder");

    let (host_session, client_session) = tokio::try_join!(
        server.accept_session(),
        ClientVideoSession::connect(
            addr,
            ClientConnectConfig {
                offer,
                preferred_width: 160,
                preferred_height: 90,
                preferred_fps: 60,
                network_policy: NetworkPolicy::TailscaleOrLoopback,
                trust_policy: TrustPolicy::PinnedFingerprint(fingerprint),
                reassembler: FrameReassemblerConfig::default(),
            }
        )
    )
    .expect("handshake succeeds");

    let slow_sink = SlowBenchSink::new(sink_delay, startup_delay);

    let (host_report, client_report) = tokio::try_join!(
        run_host_stream(
            host_session,
            Box::new(source),
            Box::new(encoder),
            video,
            total_frames,
            Vec::new(),
            None,
        ),
        run_client_stream(
            client_session,
            Box::new(decoder),
            Box::new(slow_sink),
            "client",
            0,
            Vec::new(),
            None,
        )
    )
    .expect("slow sink client stream completes cleanly");

    server.close();

    assert_eq!(host_report.frames_sent, total_frames);
    assert_eq!(client_report.metrics.frames_received, total_frames);
    client_report
}

#[tokio::test]
async fn client_stream_preserves_dependencies_across_a_short_burst() {
    // Recovery can release several complete frames at once to a healthy decoder.
    let report = stream_unpaced_burst(10, Duration::from_millis(1), Duration::ZERO).await;
    assert_eq!(report.metrics.frames_dropped_dependency, 0);
    assert_eq!(report.metrics.frames_dropped_total, 0);
    assert_eq!(report.metrics.frames_rendered, 10);
    assert_eq!(report.metrics.keyframe_requests_sent, 0);
}

#[tokio::test]
async fn client_stream_preserves_opening_chain_while_decoder_starts() {
    // Delay only the first presentation, with more deltas than the live queue can hold.
    let report = stream_unpaced_burst(14, Duration::ZERO, Duration::from_millis(90)).await;
    assert_eq!(report.metrics.frames_rendered, 14);
    assert_eq!(report.metrics.frames_dropped_total, 0);
    assert_eq!(report.metrics.keyframe_requests_sent, 0);
}

#[tokio::test]
async fn client_stream_decouples_slow_sink_and_drops_stale_non_keyframes_as_render_skip() {
    let total_frames = 40;
    let client_report =
        stream_unpaced_burst(total_frames, Duration::from_millis(12), Duration::ZERO).await;
    assert!(
        client_report.metrics.frames_dropped_render > 0,
        "expected RenderSkip drops when slow sink falls behind bounded consumer channel; got render_drops={}, rendered={}",
        client_report.metrics.frames_dropped_render,
        client_report.metrics.frames_rendered
    );
    assert_eq!(client_report.metrics.frames_dropped_network, 0);
    assert!(client_report.metrics.keyframe_requests_sent >= 1);
    assert!(client_report.metrics.frames_rendered > 0);
    assert_eq!(
        client_report.metrics.frames_rendered + client_report.metrics.frames_dropped_total,
        total_frames
    );
}

#[tokio::test]
async fn client_stream_stops_cleanly_at_max_frames_with_decoupled_consumer() {
    let dimensions = VideoDimensions::new(160, 90).expect("valid dimensions");
    let offer = NegotiationOffer {
        min_version: ProtocolVersion::CURRENT,
        max_version: ProtocolVersion::CURRENT,
        features: FeatureFlags::VIDEO_H264
            .union(FeatureFlags::KEYFRAME_REQUEST)
            .union(FeatureFlags::DIAGNOSTICS),
        codecs: vec![Codec::H264],
        app_version: env!("CARGO_PKG_VERSION").to_string(),
    };
    let video = VideoStreamParams {
        width: 160,
        height: 90,
        fps: 60,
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
    let addr = server.local_addr().expect("server local addr");
    let fingerprint = server.fingerprint();

    // Host streams continuously (max_frames = 0) while client stops after 5 frames.
    let source = SyntheticFrameSource::new(SyntheticSourceConfig {
        width: 160,
        height: 90,
        fps: 60,
        pixel_format: CapturePixelFormat::Bgra8,
        max_frames: None,
        pace_realtime: true,
    })
    .expect("synthetic source");
    let encoder = FakeVideoEncoder::new(EncoderConfig {
        dimensions,
        fps: 60,
        bitrate_kbps: 1000,
        keyframe_interval: 30,
        input_format: PixelFormat::Bgra8,
        vaapi_device: None,
    })
    .expect("fake encoder");
    let decoder = FakeVideoDecoder::new(DecoderConfig {
        dimensions,
        output_format: PixelFormat::Bgra8,
        policy: DecoderSelectionPolicy::Manual(DecoderBackendKind::Fake),
    })
    .expect("fake decoder");

    let (host_session, client_session) = tokio::try_join!(
        server.accept_session(),
        ClientVideoSession::connect(
            addr,
            ClientConnectConfig {
                offer,
                preferred_width: 160,
                preferred_height: 90,
                preferred_fps: 60,
                network_policy: NetworkPolicy::TailscaleOrLoopback,
                trust_policy: TrustPolicy::PinnedFingerprint(fingerprint),
                reassembler: FrameReassemblerConfig::default(),
            }
        )
    )
    .expect("handshake succeeds");

    let sink = quickmote_cli::sink::HeadlessBenchSink::new();

    let (host_report, client_report) = tokio::try_join!(
        run_host_stream(
            host_session,
            Box::new(source),
            Box::new(encoder),
            video,
            0,
            Vec::new(),
            None,
        ),
        run_client_stream(
            client_session,
            Box::new(decoder),
            Box::new(sink),
            "client",
            5,
            Vec::new(),
            None,
        )
    )
    .expect("max_frames client termination succeeds");

    server.close();

    assert!(host_report.frames_sent >= 5);
    assert_eq!(client_report.metrics.frames_rendered, 5);
    assert_eq!(client_report.metrics.frames_dropped_total, 0);
}

#[test]
fn reactive_click_frame_source_flips_center_box_between_dark_and_green() {
    let toggles = Arc::new(AtomicU64::new(0));
    let mut source = ReactiveClickFrameSource::new(320, 180, 60, false, Arc::clone(&toggles))
        .expect("reactive source creates cleanly");

    let roi = PixelRegion::center_box(320, 180, 120).expect("valid center roi");
    let frame0 = source.next_frame().expect("frame 0");
    let dark = sample_bgra_region(&frame0.data, 320, 180, roi).expect("sample dark");
    assert!((dark.r - 16.0).abs() < 1.0);
    assert!((dark.g - 16.0).abs() < 1.0);
    assert!((dark.b - 16.0).abs() < 1.0);

    toggles.fetch_add(1, Ordering::Release);
    let frame1 = source.next_frame().expect("frame 1");
    let green = sample_bgra_region(&frame1.data, 320, 180, roi).expect("sample green");
    assert!((green.r - 16.0).abs() < 1.0);
    assert!((green.g - 240.0).abs() < 1.0);
    assert!((green.b - 16.0).abs() < 1.0);
    assert!(dark.euclidean_distance(&green) > 200.0);

    source.stop();
}

#[tokio::test]
async fn live_quic_loopback_click_latency_bench_verifies_m3_input_and_measures_all_clicks() {
    let config = ClickLatencyBenchConfig {
        width: 320,
        height: 180,
        fps: 60,
        clicks: 6,
        encoder: EncoderChoice::Fake,
        decoder: DecoderChoice::Fake,
        bitrate_kbps: 2000,
        timeout_ms: 1000,
        color_threshold: 80.0,
        pace_realtime: false,
        connect: None,
        fingerprint: None,
        allow_loopback: true,
        output_format: OutputFormat::Json,
    };

    let report = run_click_latency_bench(&config)
        .await
        .expect("fake QUIC click-latency-bench must succeed");

    assert_eq!(report.schema_version, SCHEMA_VERSION);
    assert_eq!(report.mode, "click-latency-bench-loopback");
    assert_eq!(report.protocol_version, "1.0");
    assert_eq!(report.codec, "h264");
    assert_eq!(report.encoder_backend, "fake");
    assert_eq!(report.decoder_backend, "fake");
    assert_eq!(report.network_path, "loopback");

    let fc = report
        .functional_checks
        .as_ref()
        .expect("loopback bench reports M3 functional checks");
    assert!(fc.input_control_negotiated);
    assert!(fc.pointer_datagrams_received >= 1);
    assert!(fc.scroll_verified);
    assert!(fc.polish_utf8_verified);
    assert!(fc.cmd_to_ctrl_shortcut_verified);
    assert!(fc.terminal_ctrl_preserved_verified);
    assert!(fc.all_passed());

    assert_eq!(report.click_latency.clicks_sent, 6);
    assert_eq!(report.click_latency.clicks_detected, 6);
    assert_eq!(report.click_latency.clicks_timed_out, 0);
    assert!(report.click_latency.latency_ms.min >= 0.0);
    assert!(report.click_latency.latency_ms.p50 > 0.0);
    assert!(report.click_latency.mvp_targets.meets_all());
    assert!(report.frames_decoded >= 7);
}

#[tokio::test]
async fn host_stream_forces_immediate_keyframe_on_client_keyframe_request() {
    let dimensions = VideoDimensions::new(160, 90).expect("valid dimensions");
    let offer = NegotiationOffer {
        min_version: ProtocolVersion::CURRENT,
        max_version: ProtocolVersion::CURRENT,
        features: FeatureFlags::VIDEO_H264.union(FeatureFlags::KEYFRAME_REQUEST),
        codecs: vec![Codec::H264],
        app_version: env!("CARGO_PKG_VERSION").to_string(),
    };
    let video = VideoStreamParams {
        width: 160,
        height: 90,
        fps: 60,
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
    let addr = server.local_addr().expect("server local addr");
    let fingerprint = server.fingerprint();

    // Very large GOP interval (1000) so only frame 0 would naturally be an IDR; any second IDR
    // must come from the host honoring the client's KeyframeRequest.
    let source = SyntheticFrameSource::new(SyntheticSourceConfig {
        width: 160,
        height: 90,
        fps: 60,
        pixel_format: CapturePixelFormat::Bgra8,
        max_frames: None,
        pace_realtime: true,
    })
    .expect("synthetic source");
    let encoder = FakeVideoEncoder::new(EncoderConfig {
        dimensions,
        fps: 60,
        bitrate_kbps: 1000,
        keyframe_interval: 1_000,
        input_format: PixelFormat::Bgra8,
        vaapi_device: None,
    })
    .expect("fake encoder");

    let (host_session, mut client_session) = tokio::try_join!(
        server.accept_session(),
        ClientVideoSession::connect(
            addr,
            ClientConnectConfig {
                offer,
                preferred_width: 160,
                preferred_height: 90,
                preferred_fps: 60,
                network_policy: NetworkPolicy::TailscaleOrLoopback,
                trust_policy: TrustPolicy::PinnedFingerprint(fingerprint),
                reassembler: FrameReassemblerConfig::low_latency(),
            }
        )
    )
    .expect("handshake succeeds");

    let host_task = tokio::spawn(run_host_stream(
        host_session,
        Box::new(source),
        Box::new(encoder),
        video,
        0,
        Vec::new(),
        None,
    ));

    // Receive initial IDR frame 0 and at least one P-frame.
    let first = tokio::time::timeout(Duration::from_secs(2), client_session.recv_next_frame())
        .await
        .expect("initial frame timeout")
        .expect("initial frame ok");
    assert!(matches!(
        first,
        quickmote_transport::ClientRecvEvent::Frame { frame, .. } if frame.is_keyframe
    ));

    let second = tokio::time::timeout(Duration::from_secs(2), client_session.recv_next_frame())
        .await
        .expect("second frame timeout")
        .expect("second frame ok");
    assert!(matches!(
        second,
        quickmote_transport::ClientRecvEvent::Frame { frame, .. } if !frame.is_keyframe
    ));

    // Send an out-of-band KeyframeRequest and verify the host emits a forced IDR well before GOP 1000.
    client_session
        .send_keyframe_request(
            quickmote_protocol::KeyframeRequestReason::PacketLoss,
            Some(1),
        )
        .await
        .expect("send keyframe request");

    let mut saw_forced_idr = false;
    for _ in 0..30 {
        let evt = tokio::time::timeout(Duration::from_secs(2), client_session.recv_next_frame())
            .await
            .expect("forced IDR wait timeout")
            .expect("recv frame ok");
        if let quickmote_transport::ClientRecvEvent::Frame { frame, .. } = evt {
            if frame.is_keyframe {
                saw_forced_idr = true;
                break;
            }
        }
    }
    assert!(
        saw_forced_idr,
        "host must emit a forced IDR keyframe promptly after KeyframeRequest"
    );

    client_session
        .send_session_end("keyframe test done")
        .await
        .expect("send session end");
    client_session.close();

    let host_report = host_task
        .await
        .expect("host task join")
        .expect("host stream ok");
    server.close();
    assert!(host_report.keyframe_requests_handled >= 1);
}

struct FakeEncodedFrameSource {
    info: quickmote_capture::CaptureSourceInfo,
    sequence: u64,
    next_is_keyframe: std::sync::Arc<std::sync::atomic::AtomicBool>,
    trigger_hits: std::sync::Arc<std::sync::atomic::AtomicU64>,
    stop_hits: std::sync::Arc<std::sync::atomic::AtomicU64>,
    stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl quickmote_capture::EncodedFrameSource for FakeEncodedFrameSource {
    fn info(&self) -> &quickmote_capture::CaptureSourceInfo {
        &self.info
    }

    fn encoder_kind(&self) -> quickmote_capture::DirectEncoderKind {
        quickmote_capture::DirectEncoderKind::NvencCuda
    }

    fn next_encoded_frame(
        &mut self,
    ) -> Result<quickmote_capture::EncodedCaptureFrame, quickmote_capture::CaptureError> {
        if self.stopped.load(std::sync::atomic::Ordering::Acquire) {
            return Err(quickmote_capture::CaptureError::EndOfStream);
        }
        if self.sequence > 0 {
            std::thread::sleep(Duration::from_millis(12));
        }
        if self.stopped.load(std::sync::atomic::Ordering::Acquire) {
            return Err(quickmote_capture::CaptureError::EndOfStream);
        }
        let seq = self.sequence;
        self.sequence = self.sequence.saturating_add(1);
        let forced = self
            .next_is_keyframe
            .swap(false, std::sync::atomic::Ordering::AcqRel);
        let is_keyframe = seq == 0 || forced;
        let payload = if is_keyframe {
            vec![0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84]
        } else {
            vec![0x00, 0x00, 0x00, 0x01, 0x41, 0x9A, 0x22]
        };
        Ok(quickmote_capture::EncodedCaptureFrame {
            sequence: seq,
            is_keyframe,
            capture_start_us: seq * 16_000,
            capture_done_us: seq * 16_000 + 500,
            encode_start_us: seq * 16_000 + 500,
            encode_done_us: seq * 16_000 + 1_200,
            payload,
        })
    }

    fn request_keyframe(&mut self) -> Result<(), quickmote_capture::CaptureError> {
        self.next_is_keyframe
            .store(true, std::sync::atomic::Ordering::Release);
        Ok(())
    }

    fn keyframe_trigger(
        &self,
    ) -> Option<std::sync::Arc<dyn Fn() -> Result<(), quickmote_capture::CaptureError> + Send + Sync>>
    {
        let flag = std::sync::Arc::clone(&self.next_is_keyframe);
        let hits = std::sync::Arc::clone(&self.trigger_hits);
        Some(std::sync::Arc::new(move || {
            hits.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            flag.store(true, std::sync::atomic::Ordering::Release);
            Ok(())
        }))
    }

    fn stop_trigger(&self) -> Option<std::sync::Arc<dyn Fn() + Send + Sync>> {
        let stopped = std::sync::Arc::clone(&self.stopped);
        let hits = std::sync::Arc::clone(&self.stop_hits);
        Some(std::sync::Arc::new(move || {
            hits.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            stopped.store(true, std::sync::atomic::Ordering::Release);
        }))
    }

    fn stop(&mut self) {
        self.stopped
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

#[tokio::test]
async fn host_encoded_stream_streams_h264_and_handles_direct_keyframe_trigger() {
    let offer = NegotiationOffer {
        min_version: ProtocolVersion::CURRENT,
        max_version: ProtocolVersion::CURRENT,
        features: FeatureFlags::VIDEO_H264
            .union(FeatureFlags::KEYFRAME_REQUEST)
            .union(FeatureFlags::DIAGNOSTICS),
        codecs: vec![Codec::H264],
        app_version: env!("CARGO_PKG_VERSION").to_string(),
    };
    let video = VideoStreamParams {
        width: 1920,
        height: 1080,
        fps: 60,
        encoder_backend: EncoderBackendKind::Nvenc,
        hardware_accelerated: true,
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
    let addr = server.local_addr().expect("server local addr");
    let fingerprint = server.fingerprint();

    let trigger_hits = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let stop_hits = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let source = FakeEncodedFrameSource {
        info: quickmote_capture::CaptureSourceInfo {
            kind: quickmote_capture::CaptureSourceKind::WaylandPortalPipeWire,
            width: 1920,
            height: 1080,
            fps: 60,
            pixel_format: CapturePixelFormat::Nv12,
            display_id: "fake:direct:nvenc-cuda".to_string(),
            used_restore_token: false,
            display_picker_shown: false,
        },
        sequence: 0,
        next_is_keyframe: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        trigger_hits: std::sync::Arc::clone(&trigger_hits),
        stop_hits: std::sync::Arc::clone(&stop_hits),
        stopped: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };

    let (host_session, mut client_session) = tokio::try_join!(
        server.accept_session(),
        ClientVideoSession::connect(
            addr,
            ClientConnectConfig {
                offer,
                preferred_width: 1920,
                preferred_height: 1080,
                preferred_fps: 60,
                network_policy: NetworkPolicy::TailscaleOrLoopback,
                trust_policy: TrustPolicy::PinnedFingerprint(fingerprint),
                reassembler: FrameReassemblerConfig::low_latency(),
            }
        )
    )
    .expect("handshake succeeds");

    let host_task = tokio::spawn(quickmote_cli::run_host_encoded_stream_with_input(
        host_session,
        Box::new(source),
        quickmote_cli::HostStreamRunParams {
            video,
            max_frames: 0,
            warnings: Vec::new(),
            quality_profile: quickmote_media::QualityProfile::Auto,
            initial_bitrate_kbps: None,
        },
        Box::new(quickmote_input::NoopInputInjector::new()),
        None,
    ));

    let first = tokio::time::timeout(Duration::from_secs(2), client_session.recv_next_frame())
        .await
        .expect("initial frame timeout")
        .expect("initial frame ok");
    assert!(matches!(
        first,
        quickmote_transport::ClientRecvEvent::Frame { frame, .. } if frame.is_keyframe
    ));

    let second = tokio::time::timeout(Duration::from_secs(2), client_session.recv_next_frame())
        .await
        .expect("second frame timeout")
        .expect("second frame ok");
    assert!(matches!(
        second,
        quickmote_transport::ClientRecvEvent::Frame { frame, .. } if !frame.is_keyframe
    ));

    client_session
        .send_keyframe_request(
            quickmote_protocol::KeyframeRequestReason::PacketLoss,
            Some(1),
        )
        .await
        .expect("send keyframe request");

    let mut saw_forced_idr = false;
    for _ in 0..30 {
        let evt = tokio::time::timeout(Duration::from_secs(2), client_session.recv_next_frame())
            .await
            .expect("forced IDR wait timeout")
            .expect("recv frame ok");
        if let quickmote_transport::ClientRecvEvent::Frame { frame, .. } = evt {
            if frame.is_keyframe {
                saw_forced_idr = true;
                break;
            }
        }
    }
    assert!(
        saw_forced_idr,
        "direct encoded host stream must emit a forced IDR promptly after KeyframeRequest"
    );
    assert!(
        trigger_hits.load(std::sync::atomic::Ordering::Acquire) >= 1,
        "direct keyframe_trigger must be invoked for out-of-band KeyframeRequest"
    );

    client_session
        .send_session_end("direct encoded test done")
        .await
        .expect("send session end");
    client_session.close();

    let host_report = host_task
        .await
        .expect("host task join")
        .expect("host encoded stream ok");
    server.close();
    assert!(host_report.keyframe_requests_handled >= 1);
    assert!(host_report.hardware_accelerated);
    assert_eq!(host_report.encoder_backend, "nvenc");
    assert!(
        stop_hits.load(std::sync::atomic::Ordering::Acquire) >= 1,
        "direct stop_trigger must be invoked on session shutdown"
    );
}

#[tokio::test]
async fn client_stream_surfaces_unexpected_disconnect_reason_in_warnings() {
    let offer = quickmote_cli::default_negotiation_offer();
    let video = VideoStreamParams {
        width: 640,
        height: 360,
        fps: 60,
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
    let addr = server.local_addr().expect("server local addr");
    let fingerprint = server.fingerprint();

    let (mut host_session, client_session) = tokio::try_join!(
        server.accept_session(),
        ClientVideoSession::connect(
            addr,
            ClientConnectConfig {
                offer,
                preferred_width: 640,
                preferred_height: 360,
                preferred_fps: 60,
                network_policy: NetworkPolicy::TailscaleOrLoopback,
                trust_policy: TrustPolicy::PinnedFingerprint(fingerprint),
                reassembler: FrameReassemblerConfig::low_latency(),
            }
        )
    )
    .expect("handshake succeeds");

    let host_task = tokio::spawn(async move {
        // Reply to initial client RTT ping before ending with a diagnostic reason.
        let _ = host_session.handle_control_once().await;
        let _ = host_session.send_session_end("host pipeline error").await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        host_session.close();
    });

    let dims = quickmote_media::VideoDimensions::new(640, 360).expect("valid dims");
    let decoder = quickmote_cli::build_decoder(DecoderChoice::Fake, dims).expect("fake decoder");
    let sink = Box::new(quickmote_cli::HeadlessBenchSink::new());

    let report = run_client_stream(client_session, decoder, sink, "client", 0, Vec::new(), None)
        .await
        .expect("client stream completes cleanly with warning");

    host_task.await.expect("host task done");
    server.close();

    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("host pipeline error")),
        "expected unexpected disconnect reason in client warnings, got: {:?}",
        report.warnings
    );
}
