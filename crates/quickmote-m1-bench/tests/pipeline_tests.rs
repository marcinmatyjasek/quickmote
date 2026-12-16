use quickmote_capture::{
    CaptureError, CapturePixelFormat, CaptureSourceInfo, CaptureSourceKind, CapturedFrame,
    FrameSource, SyntheticFrameSource, SyntheticSourceConfig,
};
use quickmote_m1_bench::pipeline::{
    convert_pixel_format, frame_to_media, run_capture_encode_pipeline, PipelineRunReport,
};
use quickmote_m1_bench::BenchError;
use quickmote_media::{
    contains_keyframe, contains_parameter_sets, Codec, EncodedPacket, EncoderBackendKind,
    EncoderConfig, FakeVideoEncoder, MediaError, NegotiatedEncoder, PixelFormat, RawFrame,
    VideoDimensions, VideoEncoder,
};

#[test]
fn converts_capture_pixel_formats_and_frames_to_media() {
    assert_eq!(
        convert_pixel_format(CapturePixelFormat::Bgra8),
        PixelFormat::Bgra8
    );
    assert_eq!(
        convert_pixel_format(CapturePixelFormat::Rgb24),
        PixelFormat::Rgb24
    );
    assert_eq!(
        convert_pixel_format(CapturePixelFormat::Nv12),
        PixelFormat::Nv12
    );

    let captured = CapturedFrame {
        sequence: 7,
        width: 4,
        height: 2,
        pixel_format: CapturePixelFormat::Bgra8,
        capture_start_us: 100,
        capture_done_us: 250,
        data: vec![0xAA; 4 * 2 * 4],
    };

    let raw = frame_to_media(captured).expect("valid captured frame should convert to RawFrame");
    assert_eq!(raw.sequence, 7);
    assert_eq!(raw.dimensions.width, 4);
    assert_eq!(raw.dimensions.height, 2);
    assert_eq!(raw.pixel_format, PixelFormat::Bgra8);
    assert_eq!(raw.timestamps.capture_start_us, 100);
    assert_eq!(raw.timestamps.capture_done_us, 250);
    assert_eq!(raw.data.len(), 32);

    let mismatched = CapturedFrame {
        sequence: 8,
        width: 4,
        height: 2,
        pixel_format: CapturePixelFormat::Bgra8,
        capture_start_us: 100,
        capture_done_us: 200,
        data: vec![0u8; 3],
    };
    let err = frame_to_media(mismatched).expect_err("wrong payload size must fail conversion");
    assert!(matches!(err, BenchError::Media(_)));
}

#[test]
fn runs_synthetic_to_fake_pipeline_writes_annex_b_and_stops_on_eos() {
    let mut source = SyntheticFrameSource::new(SyntheticSourceConfig {
        width: 64,
        height: 32,
        fps: 60,
        pixel_format: CapturePixelFormat::Bgra8,
        max_frames: Some(5),
        pace_realtime: false,
    })
    .expect("synthetic source should initialize");

    let enc_cfg = EncoderConfig {
        dimensions: VideoDimensions::new(64, 32).unwrap(),
        fps: 60,
        bitrate_kbps: 4000,
        keyframe_interval: 30,
        input_format: PixelFormat::Bgra8,
        vaapi_device: None,
    };
    let mut encoder = FakeVideoEncoder::new(enc_cfg)
        .expect("fake encoder should initialize")
        .with_simulated_encode_us(500);

    let negotiated = NegotiatedEncoder {
        codec: Codec::H264,
        backend: EncoderBackendKind::Fake,
        fallback_used: false,
        reason: "selected fake backend for test".to_string(),
    };

    let mut h264_out = Vec::new();
    // Ask for 20 frames even though source ends after 5 to verify clean EndOfStream handling.
    let report: PipelineRunReport = run_capture_encode_pipeline(
        &mut source,
        &mut encoder,
        &negotiated,
        60,
        4000,
        20,
        Some(&mut h264_out),
    )
    .expect("pipeline should succeed");

    assert_eq!(report.schema_version, 1);
    assert_eq!(report.source_kind, "synthetic");
    assert_eq!(report.codec, "h264");
    assert_eq!(report.encoder_backend, "fake");
    assert!(!report.hardware_accelerated);
    assert!(!report.fallback_used);
    assert_eq!(report.width, 64);
    assert_eq!(report.height, 32);
    assert_eq!(report.target_fps, 60);
    assert_eq!(report.bitrate_kbps, 4000);
    assert!(!report.used_restore_token);
    assert!(!report.display_picker_shown);
    assert!(report.valid_annex_b_stream);
    assert_eq!(report.metrics.frames_submitted, 5);
    assert_eq!(report.metrics.frames_encoded, 5);
    assert_eq!(report.metrics.frames_dropped, 0);
    assert_eq!(report.metrics.keyframes, 1);
    assert!(!h264_out.is_empty());
    assert!(contains_parameter_sets(&h264_out));
    assert!(contains_keyframe(&h264_out));
}

struct DroppingBufferedEncoder {
    drop_odd: bool,
    invalid_payload: bool,
    buffered: Vec<EncodedPacket>,
}

impl VideoEncoder for DroppingBufferedEncoder {
    fn backend(&self) -> EncoderBackendKind {
        EncoderBackendKind::SoftwareX264
    }

    fn codec(&self) -> Codec {
        Codec::H264
    }

    fn encode(&mut self, frame: &RawFrame) -> Result<Vec<EncodedPacket>, MediaError> {
        if self.drop_odd && !frame.sequence.is_multiple_of(2) {
            return Ok(Vec::new());
        }
        let payload = if self.invalid_payload {
            vec![0xDE, 0xAD, 0xBE, 0xEF]
        } else if frame.sequence == 0 {
            vec![
                0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xC0, 0x1F, // SPS
                0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, 0x80, // PPS
                0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, // IDR
            ]
        } else {
            vec![0x00, 0x00, 0x00, 0x01, 0x41, 0x9A, 0x24] // P-slice
        };

        let pkt = EncodedPacket {
            sequence: frame.sequence,
            codec: Codec::H264,
            backend: EncoderBackendKind::SoftwareX264,
            is_keyframe: frame.sequence == 0 && !self.invalid_payload,
            capture_start_us: frame.timestamps.capture_start_us,
            capture_done_us: frame.timestamps.capture_done_us,
            encode_start_us: frame.timestamps.capture_done_us,
            encode_done_us: frame.timestamps.capture_done_us + 2_000,
            payload,
        };
        // Hold packets until finish() to verify trailing flush handling.
        self.buffered.push(pkt);
        Ok(Vec::new())
    }

    fn finish(&mut self) -> Result<Vec<EncodedPacket>, MediaError> {
        Ok(std::mem::take(&mut self.buffered))
    }
}

struct PortalMetaSource {
    info: CaptureSourceInfo,
    remaining: u64,
    seq: u64,
}

impl FrameSource for PortalMetaSource {
    fn source_info(&self) -> &CaptureSourceInfo {
        &self.info
    }

    fn next_frame(&mut self) -> Result<CapturedFrame, CaptureError> {
        if self.remaining == 0 {
            return Err(CaptureError::EndOfStream);
        }
        self.remaining -= 1;
        let seq = self.seq;
        self.seq += 1;
        Ok(CapturedFrame {
            sequence: seq,
            width: self.info.width,
            height: self.info.height,
            pixel_format: self.info.pixel_format,
            capture_start_us: seq * 16_000,
            capture_done_us: seq * 16_000 + 1_000,
            data: vec![0u8; (self.info.width * self.info.height * 4) as usize],
        })
    }

    fn stop(&mut self) {
        self.remaining = 0;
    }
}

#[test]
fn accounts_for_encoder_drops_flushes_finish_packets_and_flags_invalid_annex_b() {
    let mut source = PortalMetaSource {
        info: CaptureSourceInfo {
            kind: CaptureSourceKind::WaylandPortalPipeWire,
            width: 32,
            height: 16,
            fps: 60,
            pixel_format: CapturePixelFormat::Bgra8,
            display_id: "pipewire-42".to_string(),
            used_restore_token: true,
            display_picker_shown: false,
        },
        remaining: 4,
        seq: 0,
    };

    let mut encoder = DroppingBufferedEncoder {
        drop_odd: true,
        invalid_payload: false,
        buffered: Vec::new(),
    };

    let negotiated = NegotiatedEncoder {
        codec: Codec::H264,
        backend: EncoderBackendKind::SoftwareX264,
        fallback_used: true,
        reason: "no hardware backend available; fell back to software-x264".to_string(),
    };

    let report =
        run_capture_encode_pipeline(&mut source, &mut encoder, &negotiated, 60, 3000, 4, None)
            .expect("pipeline should complete with honest drop metrics");

    assert_eq!(report.source_kind, "wayland-portal-pipewire");
    assert!(report.used_restore_token);
    assert!(!report.display_picker_shown);
    assert!(report.fallback_used);
    assert!(!report.hardware_accelerated);
    assert!(report.valid_annex_b_stream);
    assert_eq!(report.metrics.frames_submitted, 4);
    assert_eq!(report.metrics.frames_encoded, 2);
    assert_eq!(report.metrics.frames_dropped, 2);
    assert!((report.metrics.drop_rate_percent - 50.0).abs() < 1e-6);
    assert!(
        report.warnings.iter().any(|w| w.contains("fallback")),
        "fallback warning expected: {:?}",
        report.warnings
    );

    // Now test invalid Annex-B payload detection
    let mut source2 = SyntheticFrameSource::new(SyntheticSourceConfig {
        width: 32,
        height: 16,
        fps: 60,
        pixel_format: CapturePixelFormat::Bgra8,
        max_frames: Some(2),
        pace_realtime: false,
    })
    .unwrap();
    let mut bad_encoder = DroppingBufferedEncoder {
        drop_odd: false,
        invalid_payload: true,
        buffered: Vec::new(),
    };
    let bad_report = run_capture_encode_pipeline(
        &mut source2,
        &mut bad_encoder,
        &negotiated,
        60,
        3000,
        2,
        None,
    )
    .expect("pipeline should report invalid annex-b honestly");
    assert!(!bad_report.valid_annex_b_stream);
    assert!(
        bad_report.warnings.iter().any(|w| w.contains("Annex-B")),
        "invalid Annex-B warning expected: {:?}",
        bad_report.warnings
    );
}
