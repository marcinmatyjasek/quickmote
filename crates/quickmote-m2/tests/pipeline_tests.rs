use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::Command;

use quickmote_capture::{CapturePixelFormat, SyntheticFrameSource, SyntheticSourceConfig};
use quickmote_media::{
    Codec, DecoderConfig, DecoderSelectionPolicy, EncoderBackendKind, EncoderConfig,
    FakeVideoDecoder, FakeVideoEncoder, PixelFormat, VideoDimensions,
};
use quickmote_protocol::{FeatureFlags, FrameReassemblerConfig, NegotiationOffer, ProtocolVersion};
use quickmote_transport::{
    ClientConnectConfig, ClientVideoSession, HostStreamConfig, NetworkPolicy, QuicVideoServer,
    TrustPolicy, VideoStreamParams,
};

use quickmote_m2::cli::{DecoderChoice, EncoderChoice, LoopbackBenchConfig, OutputFormat};
use quickmote_m2::runner::{
    run_client_stream, run_host_stream, run_loopback_bench, SCHEMA_VERSION,
};
use quickmote_m2::sink::{PipeViewerSink, PIPE_MAGIC_END_OF_STREAM, PIPE_MAGIC_FRAME};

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
