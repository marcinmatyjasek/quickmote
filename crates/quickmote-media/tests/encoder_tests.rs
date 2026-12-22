use quickmote_media::{
    build_ffmpeg_args, contains_keyframe, contains_parameter_sets, parse_ffmpeg_encoders_output,
    probe_ffmpeg_backend_usable, probe_ffmpeg_encoders, Codec, EncoderBackendKind, EncoderConfig,
    FakeVideoEncoder, FfmpegH264Encoder, FrameTimestamps, MediaError, MetricsCollector,
    PixelFormat, RawFrame, VideoDimensions, VideoEncoder,
};

fn base_config() -> EncoderConfig {
    EncoderConfig {
        dimensions: VideoDimensions::new(1280, 720).expect("valid 720p"),
        fps: 60,
        bitrate_kbps: 4500,
        keyframe_interval: 120,
        input_format: PixelFormat::Bgra8,
        vaapi_device: None,
    }
}

#[test]
fn build_ffmpeg_args_generates_expected_flags_for_each_backend() {
    let cfg = base_config();

    let x264 = build_ffmpeg_args(EncoderBackendKind::SoftwareX264, &cfg).expect("x264 args");
    assert_eq!(
        x264,
        vec![
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "bgra",
            "-s",
            "1280x720",
            "-r",
            "60",
            "-i",
            "pipe:0",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-tune",
            "zerolatency",
            "-bf",
            "0",
            "-x264-params",
            "repeat-headers=1:annexb=1",
            "-pix_fmt",
            "yuv420p",
            "-g",
            "120",
            "-b:v",
            "4500k",
            "-flush_packets",
            "1",
            "-f",
            "h264",
            "pipe:1",
        ]
    );

    let vt = build_ffmpeg_args(EncoderBackendKind::VideoToolbox, &cfg).expect("vt args");
    assert_eq!(
        vt,
        vec![
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "bgra",
            "-s",
            "1280x720",
            "-r",
            "60",
            "-i",
            "pipe:0",
            "-c:v",
            "h264_videotoolbox",
            "-realtime",
            "true",
            "-allow_sw",
            "1",
            "-bf",
            "0",
            "-pix_fmt",
            "nv12",
            "-g",
            "120",
            "-b:v",
            "4500k",
            "-flush_packets",
            "1",
            "-f",
            "h264",
            "pipe:1",
        ]
    );

    let nvenc = build_ffmpeg_args(EncoderBackendKind::Nvenc, &cfg).expect("nvenc args");
    assert_eq!(
        nvenc,
        vec![
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "bgra",
            "-s",
            "1280x720",
            "-r",
            "60",
            "-i",
            "pipe:0",
            "-c:v",
            "h264_nvenc",
            "-preset",
            "p3",
            "-tune",
            "ull",
            "-zerolatency",
            "1",
            "-delay",
            "0",
            "-bf",
            "0",
            "-no-scenecut",
            "1",
            "-forced-idr",
            "1",
            "-repeat-headers",
            "1",
            "-rc",
            "vbr",
            "-cq",
            "23",
            "-maxrate",
            "4500k",
            "-bufsize",
            "1125k",
            "-pix_fmt",
            "nv12",
            "-g",
            "120",
            "-b:v",
            "4500k",
            "-flush_packets",
            "1",
            "-f",
            "h264",
            "pipe:1",
        ]
    );

    let low_bitrate_cfg = EncoderConfig {
        bitrate_kbps: 600,
        ..cfg.clone()
    };
    let nvenc_low =
        build_ffmpeg_args(EncoderBackendKind::Nvenc, &low_bitrate_cfg).expect("low bitrate nvenc");
    let bufsize_pos = nvenc_low
        .iter()
        .position(|arg| arg == "-bufsize")
        .expect("-bufsize flag present");
    assert_eq!(nvenc_low[bufsize_pos + 1], "500k");

    let vaapi_cfg = EncoderConfig {
        vaapi_device: Some("/dev/dri/renderD129".to_string()),
        ..cfg.clone()
    };
    let vaapi = build_ffmpeg_args(EncoderBackendKind::VaApi, &vaapi_cfg).expect("vaapi args");
    assert_eq!(
        vaapi,
        vec![
            "-hide_banner",
            "-loglevel",
            "error",
            "-vaapi_device",
            "/dev/dri/renderD129",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "bgra",
            "-s",
            "1280x720",
            "-r",
            "60",
            "-i",
            "pipe:0",
            "-vf",
            "format=nv12,hwupload",
            "-c:v",
            "h264_vaapi",
            "-bf",
            "0",
            "-g",
            "120",
            "-b:v",
            "4500k",
            "-flush_packets",
            "1",
            "-f",
            "h264",
            "pipe:1",
        ]
    );

    let fake_err = build_ffmpeg_args(EncoderBackendKind::Fake, &cfg)
        .expect_err("fake backend has no ffmpeg args");
    assert!(matches!(fake_err, MediaError::UnsupportedBackend { .. }));
}

#[test]
fn build_ffmpeg_args_nvenc_accepts_nv12_input_directly() {
    let cfg = EncoderConfig {
        dimensions: VideoDimensions::new(1920, 1200).expect("valid 1920x1200"),
        fps: 60,
        bitrate_kbps: 8000,
        keyframe_interval: 120,
        input_format: PixelFormat::Nv12,
        vaapi_device: None,
    };

    let args = build_ffmpeg_args(EncoderBackendKind::Nvenc, &cfg).expect("nvenc nv12 args");
    let input_pos = args
        .iter()
        .position(|arg| arg == "-i")
        .expect("-i flag present");
    let input_pix_fmt_pos = args[..input_pos]
        .iter()
        .position(|arg| arg == "-pix_fmt")
        .expect("input -pix_fmt flag present");
    assert_eq!(args[input_pix_fmt_pos + 1], "nv12");

    let output_pix_fmt_pos = args[input_pos..]
        .iter()
        .position(|arg| arg == "-pix_fmt")
        .map(|offset| input_pos + offset)
        .expect("output -pix_fmt flag present");
    assert_eq!(args[output_pix_fmt_pos + 1], "nv12");

    let cq_pos = args
        .iter()
        .position(|arg| arg == "-cq")
        .expect("-cq flag present");
    assert_eq!(args[cq_pos + 1], "23");

    let bufsize_pos = args
        .iter()
        .position(|arg| arg == "-bufsize")
        .expect("-bufsize flag present");
    assert_eq!(args[bufsize_pos + 1], "2000k");
}

#[test]
fn parse_ffmpeg_encoders_output_extracts_backends_and_codecs() {
    let sample_output = "\
Encoders:
 V..... = Video
 A..... = Audio
 ------
 V..... libsvtav1            SVT-AV1 encoder (codec av1)
 V....D libx264              libx264 H.264 / AVC (codec h264)
 V....D libx264rgb           libx264 RGB (codec h264)
 V....D h264_videotoolbox    VideoToolbox H.264 Encoder (codec h264)
 V....D h264_vaapi           H.264/AVC (VAAPI) (codec h264)
 V....D h264_nvenc           NVIDIA NVENC H.264 encoder (codec h264)
 V....D hevc_videotoolbox    VideoToolbox H.265 Encoder (codec hevc)
 A....D aac                  AAC (Advanced Audio Coding)
";

    let caps = parse_ffmpeg_encoders_output(sample_output);
    assert_eq!(
        caps.available_backends,
        vec![
            EncoderBackendKind::VaApi,
            EncoderBackendKind::Nvenc,
            EncoderBackendKind::VideoToolbox,
            EncoderBackendKind::SoftwareX264,
        ]
    );
    assert_eq!(
        caps.supported_codecs,
        vec![Codec::H264, Codec::Hevc, Codec::Av1]
    );
}

fn synthetic_frame(
    sequence: u64,
    dims: VideoDimensions,
    format: PixelFormat,
    capture_start_us: u64,
    capture_done_us: u64,
) -> RawFrame {
    let size = format
        .bytes_per_frame(dims.width, dims.height)
        .expect("valid size");
    let mut data = vec![0u8; size];
    // Deterministic gradient pattern varying by sequence number
    for (i, byte) in data.iter_mut().enumerate() {
        *byte = ((i as u64).wrapping_add(sequence.wrapping_mul(17)) & 0xFF) as u8;
    }
    RawFrame::new(
        sequence,
        dims,
        format,
        FrameTimestamps {
            capture_start_us,
            capture_done_us,
        },
        data,
    )
    .expect("valid raw frame")
}

#[test]
fn fake_video_encoder_emits_valid_annex_b_gops_and_validates_frames() {
    let dims = VideoDimensions::new(64, 36).expect("valid dims");
    let cfg = EncoderConfig {
        dimensions: dims,
        fps: 30,
        bitrate_kbps: 1000,
        keyframe_interval: 3,
        input_format: PixelFormat::Bgra8,
        vaapi_device: None,
    };

    let mut encoder = FakeVideoEncoder::new(cfg).expect("fake encoder init");
    assert_eq!(encoder.backend(), EncoderBackendKind::Fake);
    assert_eq!(encoder.codec(), Codec::H264);

    let mut metrics = MetricsCollector::new();
    for seq in 0u64..4 {
        let frame = synthetic_frame(
            seq,
            dims,
            PixelFormat::Bgra8,
            seq * 33_000,
            seq * 33_000 + 2_000,
        );
        metrics.record_submitted();
        let packets = encoder.encode(&frame).expect("encode should succeed");
        assert_eq!(packets.len(), 1);
        let pkt = &packets[0];
        assert_eq!(pkt.sequence, seq);
        assert_eq!(pkt.codec, Codec::H264);
        assert_eq!(pkt.backend, EncoderBackendKind::Fake);

        if seq % 3 == 0 {
            assert!(pkt.is_keyframe);
            assert!(contains_keyframe(&pkt.payload));
            assert!(contains_parameter_sets(&pkt.payload));
        } else {
            assert!(!pkt.is_keyframe);
            assert!(!contains_keyframe(&pkt.payload));
            assert!(!contains_parameter_sets(&pkt.payload));
        }
        metrics.record_encoded(pkt);
    }

    // Mismatched dimensions must fail
    let wrong_dims_frame = synthetic_frame(
        99,
        VideoDimensions::new(32, 32).expect("valid"),
        PixelFormat::Bgra8,
        0,
        100,
    );
    assert!(matches!(
        encoder.encode(&wrong_dims_frame),
        Err(MediaError::InvalidDimensions { .. })
    ));

    // Mismatched pixel format must fail
    let wrong_fmt_frame = synthetic_frame(100, dims, PixelFormat::Rgb24, 0, 100);
    assert!(matches!(
        encoder.encode(&wrong_fmt_frame),
        Err(MediaError::InvalidConfig { .. })
    ));

    // Mutated payload length must fail before encoding
    let mut truncated_frame = synthetic_frame(101, dims, PixelFormat::Bgra8, 0, 100);
    truncated_frame.data.truncate(16);
    assert!(matches!(
        encoder.encode(&truncated_frame),
        Err(MediaError::FrameSizeMismatch { actual: 16, .. })
    ));

    assert!(encoder.finish().expect("finish").is_empty());

    let summary = metrics.summarize(132_000);
    assert_eq!(summary.frames_submitted, 4);
    assert_eq!(summary.frames_encoded, 4);
    assert_eq!(summary.keyframes, 2);
}

#[test]
fn ffmpeg_encoder_rejects_fake_backend() {
    let err = FfmpegH264Encoder::new(EncoderBackendKind::Fake, base_config())
        .expect_err("FfmpegH264Encoder must reject Fake backend");
    assert!(matches!(err, MediaError::UnsupportedBackend { .. }));

    let probe_err = probe_ffmpeg_backend_usable(EncoderBackendKind::Fake, &base_config())
        .expect_err("probe_ffmpeg_backend_usable must reject Fake backend");
    assert!(matches!(probe_err, MediaError::UnsupportedBackend { .. }));
}

#[test]
fn probe_ffmpeg_backend_usable_validates_live_software_and_invalid_vaapi_device() {
    let caps = probe_ffmpeg_encoders();
    if caps.available_backends.is_empty() {
        return;
    }

    let cfg = base_config();
    if caps
        .available_backends
        .contains(&EncoderBackendKind::SoftwareX264)
    {
        probe_ffmpeg_backend_usable(EncoderBackendKind::SoftwareX264, &cfg)
            .expect("libx264 probe should succeed when listed by ffmpeg");
    }

    if caps.available_backends.contains(&EncoderBackendKind::VaApi) {
        let invalid_vaapi_cfg = EncoderConfig {
            vaapi_device: Some("/dev/dri/nonexistent_quickmote_probe_node".to_string()),
            ..cfg
        };
        let err = probe_ffmpeg_backend_usable(EncoderBackendKind::VaApi, &invalid_vaapi_cfg)
            .expect_err("invalid VA-API render node must fail runtime probe");
        assert!(
            matches!(
                err,
                MediaError::EncoderProcess { .. } | MediaError::Io { .. }
            ),
            "unexpected error variant: {err:?}"
        );
    }
}

#[test]
fn ffmpeg_h264_encoder_live_software_x264_and_videotoolbox_produce_valid_annex_b() {
    let caps = probe_ffmpeg_encoders();
    if caps.available_backends.is_empty() {
        // Gracefully pass on hosts without ffmpeg installed.
        return;
    }

    let mut backends_to_test = Vec::new();
    if caps
        .available_backends
        .contains(&EncoderBackendKind::SoftwareX264)
    {
        backends_to_test.push(EncoderBackendKind::SoftwareX264);
    }
    if cfg!(target_os = "macos")
        && caps
            .available_backends
            .contains(&EncoderBackendKind::VideoToolbox)
    {
        backends_to_test.push(EncoderBackendKind::VideoToolbox);
    }

    let dims = VideoDimensions::new(320, 180).expect("valid 320x180");
    let cfg = EncoderConfig {
        dimensions: dims,
        fps: 30,
        bitrate_kbps: 800,
        keyframe_interval: 30,
        input_format: PixelFormat::Bgra8,
        vaapi_device: None,
    };

    for backend in backends_to_test {
        let mut encoder = FfmpegH264Encoder::new(backend, cfg.clone())
            .unwrap_or_else(|e| panic!("failed to start ffmpeg encoder for {backend}: {e}"));
        assert_eq!(encoder.backend(), backend);
        assert_eq!(encoder.codec(), Codec::H264);

        let mut packets = Vec::new();
        for seq in 0u64..5 {
            let frame = synthetic_frame(
                seq,
                dims,
                PixelFormat::Bgra8,
                seq * 33_333,
                seq * 33_333 + 1_000,
            );
            packets.extend(
                encoder
                    .encode(&frame)
                    .unwrap_or_else(|e| panic!("encode failed for {backend} frame {seq}: {e}")),
            );
        }
        packets.extend(
            encoder
                .finish()
                .unwrap_or_else(|e| panic!("finish failed for {backend}: {e}")),
        );
        // Second finish is idempotent
        assert!(encoder.finish().expect("second finish").is_empty());

        // Encoding after finish must return an error cleanly
        let post_finish_frame = synthetic_frame(99, dims, PixelFormat::Bgra8, 0, 100);
        assert!(encoder.encode(&post_finish_frame).is_err());

        assert_eq!(
            packets.len(),
            5,
            "expected 5 Access Units from 5 input frames on {backend}"
        );

        let mut combined = Vec::new();
        for (idx, pkt) in packets.iter().enumerate() {
            assert_eq!(pkt.sequence, idx as u64);
            assert_eq!(pkt.codec, Codec::H264);
            assert_eq!(pkt.backend, backend);
            assert!(!pkt.payload.is_empty());
            assert!(pkt.encode_done_us >= pkt.encode_start_us);
            combined.extend_from_slice(&pkt.payload);
        }

        assert!(
            packets.iter().any(|p| p.is_keyframe),
            "expected at least one IDR keyframe packet on {backend}"
        );
        assert!(
            contains_keyframe(&combined),
            "expected IDR slice in Annex-B output on {backend}"
        );
        assert!(
            contains_parameter_sets(&combined),
            "expected SPS and PPS in Annex-B output on {backend}"
        );
    }
}

#[test]
fn fake_video_encoder_request_keyframe_forces_immediate_idr_off_gop_boundary() {
    let dims = VideoDimensions::new(64, 36).expect("valid dims");
    let cfg = EncoderConfig {
        dimensions: dims,
        fps: 60,
        bitrate_kbps: 1000,
        keyframe_interval: 120,
        input_format: PixelFormat::Bgra8,
        vaapi_device: None,
    };

    let mut encoder = FakeVideoEncoder::new(cfg).expect("fake encoder init");

    // Frame 0 is an IDR keyframe on the initial GOP boundary.
    let f0 = synthetic_frame(0, dims, PixelFormat::Bgra8, 0, 1_000);
    let p0 = encoder.encode(&f0).expect("encode f0");
    assert_eq!(p0.len(), 1);
    assert!(p0[0].is_keyframe);

    // Frame 1 is a normal P-frame.
    let f1 = synthetic_frame(1, dims, PixelFormat::Bgra8, 16_666, 17_666);
    let p1 = encoder.encode(&f1).expect("encode f1");
    assert_eq!(p1.len(), 1);
    assert!(!p1[0].is_keyframe);

    // Requesting a keyframe forces an immediate IDR with SPS+PPS on non-GOP frame 2.
    encoder
        .request_keyframe()
        .expect("request_keyframe succeeds");
    let f2 = synthetic_frame(2, dims, PixelFormat::Bgra8, 33_332, 34_332);
    let p2 = encoder.encode(&f2).expect("encode f2");
    assert_eq!(p2.len(), 1);
    assert!(p2[0].is_keyframe);
    assert!(contains_keyframe(&p2[0].payload));
    assert!(contains_parameter_sets(&p2[0].payload));

    // Subsequent frame 3 returns to P-frame encoding.
    let f3 = synthetic_frame(3, dims, PixelFormat::Bgra8, 49_998, 50_998);
    let p3 = encoder.encode(&f3).expect("encode f3");
    assert_eq!(p3.len(), 1);
    assert!(!p3[0].is_keyframe);
}

#[test]
fn ffmpeg_h264_encoder_request_keyframe_restarts_and_emits_immediate_idr() {
    let caps = probe_ffmpeg_encoders();
    if !caps
        .available_backends
        .contains(&EncoderBackendKind::SoftwareX264)
    {
        return;
    }

    let dims = VideoDimensions::new(320, 180).expect("valid 320x180");
    let cfg = EncoderConfig {
        dimensions: dims,
        fps: 30,
        bitrate_kbps: 800,
        keyframe_interval: 120,
        input_format: PixelFormat::Bgra8,
        vaapi_device: None,
    };

    let mut encoder =
        FfmpegH264Encoder::new(EncoderBackendKind::SoftwareX264, cfg).expect("ffmpeg x264 init");

    // FFmpeg can take longer than one encode call's 16 ms polling window
    // to start. Check the original frame sequences even when output is delayed.
    let frame = |seq| {
        let start = seq * 33_333;
        synthetic_frame(seq, dims, PixelFormat::Bgra8, start, start + 1_000)
    };
    let mut before = Vec::new();
    let mut next = 0;
    while before.len() < 2 && next < 30 {
        before.extend(encoder.encode(&frame(next)).expect("encode before request"));
        next += 1;
    }
    assert!(before.iter().any(|p| p.sequence == 0 && p.is_keyframe));
    assert!(before.iter().any(|p| p.sequence == 1 && !p.is_keyframe));

    encoder
        .request_keyframe()
        .expect("ffmpeg request_keyframe succeeds");

    let mut after = encoder.encode(&frame(next)).expect("encode after request");
    after.extend(encoder.finish().expect("finish after forced keyframe"));
    assert!(
        after
            .iter()
            .any(|p| p.sequence == next && p.is_keyframe && contains_parameter_sets(&p.payload)),
        "restarted ffmpeg encoder must emit immediate SPS+PPS+IDR on next frame"
    );

    // Calling request_keyframe after finish() must be a safe no-op.
    encoder
        .request_keyframe()
        .expect("request_keyframe after finish is a no-op");
}
