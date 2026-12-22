use std::thread;
use std::time::{Duration, Instant};

use quickmote_media::decoder::probe_ffmpeg_decoder_usable_for_codec;
use quickmote_media::{
    build_ffmpeg_decoder_args, build_ffmpeg_decoder_args_for_codec, parse_ffmpeg_hwaccels_output,
    probe_ffmpeg_decoder_usable, probe_ffmpeg_encoders, probe_ffmpeg_hwaccels,
    select_decoder_backend, Codec, DecodedFrame, DecoderBackendKind, DecoderConfig,
    DecoderSelectionPolicy, EncodedPacket, EncoderBackendKind, EncoderConfig, FakeVideoDecoder,
    FakeVideoEncoder, FfmpegH264Decoder, FfmpegH264Encoder, FrameTimestamps, MediaError,
    PixelFormat, RawFrame, VideoDecoder, VideoDimensions, VideoEncoder,
};

fn base_decoder_config(policy: DecoderSelectionPolicy) -> DecoderConfig {
    DecoderConfig {
        dimensions: VideoDimensions::new(320, 180).expect("valid 320x180"),
        output_format: PixelFormat::Bgra8,
        policy,
    }
}

#[test]
fn decoder_backend_kind_metadata_and_display() {
    assert_eq!(DecoderBackendKind::VideoToolbox.as_str(), "videotoolbox");
    assert_eq!(DecoderBackendKind::VaApi.as_str(), "vaapi");
    assert_eq!(DecoderBackendKind::Nvdec.as_str(), "nvdec");
    assert_eq!(DecoderBackendKind::SoftwareH264.as_str(), "software-h264");
    assert_eq!(DecoderBackendKind::Fake.as_str(), "fake");

    assert!(DecoderBackendKind::VideoToolbox.is_hardware());
    assert!(DecoderBackendKind::VaApi.is_hardware());
    assert!(DecoderBackendKind::Nvdec.is_hardware());
    assert!(!DecoderBackendKind::SoftwareH264.is_hardware());
    assert!(!DecoderBackendKind::Fake.is_hardware());

    assert_eq!(
        format!("{}", DecoderBackendKind::VideoToolbox),
        "videotoolbox"
    );
    assert_eq!(
        format!("{}", DecoderBackendKind::SoftwareH264),
        "software-h264"
    );
}

#[test]
fn decoder_config_validates_dimensions_and_pixel_format() {
    let valid = base_decoder_config(DecoderSelectionPolicy::AutoHardwareFirst);
    assert!(valid.validate().is_ok());

    let zero_dims = DecoderConfig {
        dimensions: VideoDimensions {
            width: 0,
            height: 180,
        },
        output_format: PixelFormat::Bgra8,
        policy: DecoderSelectionPolicy::SoftwareOnly,
    };
    assert!(matches!(
        zero_dims.validate(),
        Err(MediaError::InvalidDimensions { .. })
    ));

    let odd_nv12 = DecoderConfig {
        dimensions: VideoDimensions::new(321, 180).expect("321x180 valid for bgra"),
        output_format: PixelFormat::Nv12,
        policy: DecoderSelectionPolicy::SoftwareOnly,
    };
    assert!(matches!(
        odd_nv12.validate(),
        Err(MediaError::InvalidDimensions { .. })
    ));
}

#[test]
fn decoded_frame_durations_and_validation() {
    let dims = VideoDimensions::new(16, 16).expect("valid 16x16");
    let expected = PixelFormat::Bgra8
        .bytes_per_frame(dims.width, dims.height)
        .expect("bgra size");

    let frame = DecodedFrame {
        sequence: 7,
        dimensions: dims,
        pixel_format: PixelFormat::Bgra8,
        backend: DecoderBackendKind::SoftwareH264,
        is_keyframe: true,
        capture_start_us: 1_000,
        capture_done_us: 3_500,
        encode_start_us: 3_500,
        encode_done_us: 5_000,
        decode_start_us: 6_000,
        decode_done_us: 8_250,
        data: vec![0xAA; expected],
    };

    assert!(frame.validate().is_ok());
    assert_eq!(frame.capture_duration_us(), 2_500);
    assert_eq!(frame.encode_duration_us(), 1_500);
    assert_eq!(frame.decode_duration_us(), 2_250);

    // Saturating subtraction on inverted timestamps
    let inverted = DecodedFrame {
        capture_start_us: 500,
        capture_done_us: 100,
        encode_start_us: 500,
        encode_done_us: 100,
        decode_start_us: 500,
        decode_done_us: 100,
        ..frame.clone()
    };
    assert_eq!(inverted.capture_duration_us(), 0);
    assert_eq!(inverted.encode_duration_us(), 0);
    assert_eq!(inverted.decode_duration_us(), 0);

    // Mismatched buffer length fails validation
    let bad_len = DecodedFrame {
        data: vec![0u8; expected - 4],
        ..frame
    };
    assert!(matches!(
        bad_len.validate(),
        Err(MediaError::FrameSizeMismatch {
            expected: e,
            actual: a
        }) if e == expected && a == expected - 4
    ));
}

#[test]
fn parse_ffmpeg_hwaccels_output_extracts_known_backends() {
    let sample = "\
Hardware acceleration methods:
videotoolbox
vaapi
cuda
vdpau
vulkan
videotoolbox
";
    let hw = parse_ffmpeg_hwaccels_output(sample);
    assert_eq!(
        hw,
        vec![
            DecoderBackendKind::VideoToolbox,
            DecoderBackendKind::VaApi,
            DecoderBackendKind::Nvdec,
        ]
    );

    assert!(parse_ffmpeg_hwaccels_output("").is_empty());
    assert!(parse_ffmpeg_hwaccels_output("Hardware acceleration methods:\n").is_empty());
}

#[test]
fn select_decoder_backend_respects_policy_and_platform_preference() {
    let all_hw = [
        DecoderBackendKind::Nvdec,
        DecoderBackendKind::VaApi,
        DecoderBackendKind::VideoToolbox,
    ];

    let auto = select_decoder_backend(DecoderSelectionPolicy::AutoHardwareFirst, &all_hw)
        .expect("auto selects hw");
    if cfg!(target_os = "macos") {
        assert_eq!(auto, DecoderBackendKind::VideoToolbox);
    } else {
        assert_eq!(auto, DecoderBackendKind::VaApi);
    }

    // VaApi preferred over Nvdec when VideoToolbox absent
    let linux_hw = [DecoderBackendKind::Nvdec, DecoderBackendKind::VaApi];
    assert_eq!(
        select_decoder_backend(DecoderSelectionPolicy::AutoHardwareFirst, &linux_hw)
            .expect("vaapi preferred over nvdec"),
        DecoderBackendKind::VaApi
    );

    // Falls back to SoftwareH264 when no hardware backends are available
    assert_eq!(
        select_decoder_backend(DecoderSelectionPolicy::AutoHardwareFirst, &[])
            .expect("software fallback"),
        DecoderBackendKind::SoftwareH264
    );

    // SoftwareOnly ignores available hardware
    assert_eq!(
        select_decoder_backend(DecoderSelectionPolicy::SoftwareOnly, &all_hw)
            .expect("software only"),
        DecoderBackendKind::SoftwareH264
    );

    // Manual succeeds when backend is available or software/fake
    assert_eq!(
        select_decoder_backend(
            DecoderSelectionPolicy::Manual(DecoderBackendKind::Nvdec),
            &all_hw
        )
        .expect("manual nvdec"),
        DecoderBackendKind::Nvdec
    );
    assert_eq!(
        select_decoder_backend(
            DecoderSelectionPolicy::Manual(DecoderBackendKind::SoftwareH264),
            &[]
        )
        .expect("manual software"),
        DecoderBackendKind::SoftwareH264
    );

    // Manual hardware fails when unavailable
    let missing = select_decoder_backend(
        DecoderSelectionPolicy::Manual(DecoderBackendKind::VideoToolbox),
        &[DecoderBackendKind::VaApi],
    )
    .expect_err("unavailable manual hw must error");
    assert!(matches!(missing, MediaError::NoSuitableBackend { .. }));
}

#[test]
fn build_ffmpeg_decoder_args_generates_expected_flags_for_each_backend() {
    let cfg = base_decoder_config(DecoderSelectionPolicy::AutoHardwareFirst);

    let sw = build_ffmpeg_decoder_args(DecoderBackendKind::SoftwareH264, &cfg).expect("sw args");
    assert!(sw.contains(&"-flags".to_string()));
    assert!(sw.contains(&"low_delay".to_string()));
    assert!(sw.windows(2).any(|w| w == ["-f", "h264"]));
    assert!(sw.windows(2).any(|w| w == ["-i", "pipe:0"]));
    assert!(sw.windows(2).any(|w| w == ["-f", "rawvideo"]));
    assert!(sw.windows(2).any(|w| w == ["-pix_fmt", "bgra"]));
    assert!(sw.windows(2).any(|w| w == ["-s", "320x180"]));
    assert_eq!(sw.last().map(String::as_str), Some("pipe:1"));
    assert!(!sw.contains(&"-hwaccel".to_string()));

    let vt = build_ffmpeg_decoder_args(DecoderBackendKind::VideoToolbox, &cfg).expect("vt args");
    assert!(vt.windows(2).any(|w| w == ["-hwaccel", "videotoolbox"]));

    let vaapi = build_ffmpeg_decoder_args(DecoderBackendKind::VaApi, &cfg).expect("vaapi args");
    assert!(vaapi.windows(2).any(|w| w == ["-hwaccel", "vaapi"]));

    let nvdec = build_ffmpeg_decoder_args(DecoderBackendKind::Nvdec, &cfg).expect("nvdec args");
    assert!(nvdec.windows(2).any(|w| w == ["-hwaccel", "cuda"]));

    let fake_err = build_ffmpeg_decoder_args(DecoderBackendKind::Fake, &cfg)
        .expect_err("fake backend has no ffmpeg args");
    assert!(matches!(fake_err, MediaError::NoSuitableBackend { .. }));
}

fn assert_send<T: Send>() {}

fn synthetic_raw_frame(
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
fn fake_video_decoder_waits_for_idr_validates_payload_and_encodes_sequence_in_pixels() {
    assert_send::<FakeVideoDecoder>();

    let dims = VideoDimensions::new(64, 36).expect("valid dims");
    let enc_cfg = EncoderConfig {
        dimensions: dims,
        fps: 30,
        bitrate_kbps: 1000,
        keyframe_interval: 3,
        input_format: PixelFormat::Bgra8,
        vaapi_device: None,
    };
    let dec_cfg = DecoderConfig {
        dimensions: dims,
        output_format: PixelFormat::Bgra8,
        policy: DecoderSelectionPolicy::Manual(DecoderBackendKind::Fake),
    };

    let mut encoder = FakeVideoEncoder::new(enc_cfg).expect("fake encoder");
    let mut decoder = FakeVideoDecoder::new(dec_cfg)
        .expect("fake decoder")
        .with_simulated_decode_us(750);

    assert_eq!(decoder.backend(), DecoderBackendKind::Fake);
    assert!(!decoder.is_hardware());

    // Invalid payload (no Annex-B start codes) must fail
    let garbage_pkt = EncodedPacket {
        sequence: 0,
        codec: Codec::H264,
        backend: EncoderBackendKind::Fake,
        is_keyframe: true,
        capture_start_us: 0,
        capture_done_us: 100,
        encode_start_us: 100,
        encode_done_us: 200,
        payload: vec![0x12, 0x34, 0x56, 0x78],
    };
    assert!(matches!(
        decoder.decode(&garbage_pkt),
        Err(MediaError::InvalidConfig { .. })
    ));

    // Non-H.264 packet must fail
    let hevc_pkt = EncodedPacket {
        codec: Codec::Hevc,
        payload: vec![0x00, 0x00, 0x00, 0x01, 0x65, 0x88],
        ..garbage_pkt.clone()
    };
    assert!(matches!(
        decoder.decode(&hevc_pkt),
        Err(MediaError::InvalidConfig { .. })
    ));

    // Non-keyframe before first IDR is ignored (returns empty Vec)
    let p_frame_before_idr = EncodedPacket {
        sequence: 1,
        codec: Codec::H264,
        backend: EncoderBackendKind::Fake,
        is_keyframe: false,
        capture_start_us: 0,
        capture_done_us: 100,
        encode_start_us: 100,
        encode_done_us: 200,
        payload: vec![0x00, 0x00, 0x00, 0x01, 0x41, 0x9A, 0x24],
    };
    assert!(decoder
        .decode(&p_frame_before_idr)
        .expect("non-idr before keyframe ignored")
        .is_empty());

    // Encode 4 frames (seq 0 is IDR, seq 1..2 are P-frames, seq 3 is IDR) and decode all of them
    let expected_bytes = PixelFormat::Bgra8
        .bytes_per_frame(dims.width, dims.height)
        .expect("bgra size");
    for seq in 0u64..4 {
        let raw = synthetic_raw_frame(
            seq,
            dims,
            PixelFormat::Bgra8,
            seq * 33_000,
            seq * 33_000 + 2_000,
        );
        let packets = encoder.encode(&raw).expect("encode");
        assert_eq!(packets.len(), 1);

        let decoded = decoder.decode(&packets[0]).expect("decode");
        assert_eq!(decoded.len(), 1);
        let frame = &decoded[0];
        assert!(frame.validate().is_ok());
        assert_eq!(frame.sequence, seq);
        assert_eq!(frame.dimensions, dims);
        assert_eq!(frame.pixel_format, PixelFormat::Bgra8);
        assert_eq!(frame.backend, DecoderBackendKind::Fake);
        assert_eq!(frame.is_keyframe, seq % 3 == 0);
        assert_eq!(frame.capture_duration_us(), 2_000);
        assert_eq!(frame.encode_duration_us(), 1_000);
        assert_eq!(frame.decode_duration_us(), 750);
        assert_eq!(frame.data.len(), expected_bytes);
        // Leading 8 bytes encode packet.sequence in big-endian for deterministic pixel integrity checks
        assert_eq!(&frame.data[..8], &seq.to_be_bytes());
        assert!(frame.data.iter().any(|&b| b != 0));
    }

    assert!(decoder.flush().expect("flush").is_empty());
    assert!(!decoder.has_pending_frames());
    assert!(decoder
        .try_recv_decoded()
        .expect("default try_recv_decoded")
        .is_empty());
}

#[test]
fn build_ffmpeg_decoder_args_includes_slice_threading_and_passthrough_fps_mode() {
    let cfg = base_decoder_config(DecoderSelectionPolicy::SoftwareOnly);

    for (codec, codec_str) in [(Codec::H264, "h264"), (Codec::Hevc, "hevc")] {
        let args =
            build_ffmpeg_decoder_args_for_codec(DecoderBackendKind::SoftwareH264, &cfg, codec)
                .expect("codec args");

        let thread_type_pos = args
            .windows(2)
            .position(|w| w == ["-thread_type", "slice"])
            .expect("args must include -thread_type slice");
        let input_fmt_pos = args
            .windows(2)
            .position(|w| w == ["-f", codec_str])
            .expect("args must include -f <codec>");
        assert!(
            thread_type_pos < input_fmt_pos,
            "-thread_type slice must appear before -f {codec_str}: {args:?}"
        );

        let fps_mode_pos = args
            .windows(2)
            .position(|w| w == ["-fps_mode", "passthrough"])
            .expect("args must include -fps_mode passthrough");
        let rawvideo_pos = args
            .windows(2)
            .position(|w| w == ["-f", "rawvideo"])
            .expect("args must include -f rawvideo");
        assert!(
            fps_mode_pos < rawvideo_pos,
            "-fps_mode passthrough must appear before -f rawvideo: {args:?}"
        );
    }
}

#[test]
fn probe_ffmpeg_decoder_usable_for_codec_supports_h264_and_hevc_and_rejects_invalid() {
    assert!(matches!(
        probe_ffmpeg_decoder_usable_for_codec(DecoderBackendKind::Fake, Codec::H264),
        Err(MediaError::NoSuitableBackend { .. })
    ));
    assert!(matches!(
        probe_ffmpeg_decoder_usable_for_codec(DecoderBackendKind::Fake, Codec::Hevc),
        Err(MediaError::NoSuitableBackend { .. })
    ));
    assert!(matches!(
        probe_ffmpeg_decoder_usable_for_codec(DecoderBackendKind::SoftwareH264, Codec::Av1),
        Err(MediaError::InvalidConfig { .. })
    ));

    let caps = probe_ffmpeg_encoders();
    if caps.available_backends.is_empty() {
        return;
    }

    probe_ffmpeg_decoder_usable_for_codec(DecoderBackendKind::SoftwareH264, Codec::H264)
        .expect("software H.264 probe should succeed when ffmpeg is available");
    probe_ffmpeg_decoder_usable_for_codec(DecoderBackendKind::SoftwareH264, Codec::Hevc)
        .expect("software HEVC probe should succeed when ffmpeg is available");
}

#[test]
fn ffmpeg_decoder_try_recv_decoded_delivers_frames_asynchronously_without_flush() {
    let caps = probe_ffmpeg_encoders();
    if !caps
        .available_backends
        .contains(&EncoderBackendKind::SoftwareX264)
    {
        return;
    }

    let dims = VideoDimensions::new(320, 180).expect("valid 320x180");
    let enc_cfg = EncoderConfig {
        dimensions: dims,
        fps: 30,
        bitrate_kbps: 800,
        keyframe_interval: 30,
        input_format: PixelFormat::Bgra8,
        vaapi_device: None,
    };

    let mut encoder = FfmpegH264Encoder::new(EncoderBackendKind::SoftwareX264, enc_cfg)
        .expect("start libx264 encoder");
    let mut packets = Vec::new();
    for seq in 0u64..4 {
        let raw = synthetic_raw_frame(
            seq,
            dims,
            PixelFormat::Bgra8,
            seq * 33_333,
            seq * 33_333 + 1_500,
        );
        packets.extend(encoder.encode(&raw).expect("encode frame"));
    }
    packets.extend(encoder.finish().expect("finish encoder"));
    assert_eq!(packets.len(), 4);
    assert!(packets[0].is_keyframe);

    let dec_cfg = DecoderConfig {
        dimensions: dims,
        output_format: PixelFormat::Bgra8,
        policy: DecoderSelectionPolicy::SoftwareOnly,
    };
    let mut decoder = FfmpegH264Decoder::new(dec_cfg).expect("create software decoder");
    assert!(!decoder.has_pending_frames());

    // Submit packets 0..3 and do NOT call flush(). Because ffmpeg decodes asynchronously in its
    // subprocess, decode() may return before stdout_thread receives the raw frames; polling
    // try_recv_decoded() must drain them without waiting for more packets or flush().
    let mut decoded = Vec::new();
    for pkt in &packets {
        decoded.extend(decoder.decode(pkt).expect("submit packet"));
    }
    assert!(
        decoder.has_pending_frames() || !decoded.is_empty(),
        "decoder must either have emitted frames or track pending frames"
    );

    let mut polled_via_try_recv = 0usize;
    let deadline = Instant::now() + Duration::from_secs(2);
    while decoded.is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
        let batch = decoder.try_recv_decoded().expect("poll try_recv_decoded");
        polled_via_try_recv += batch.len();
        decoded.extend(batch);
    }

    assert!(
        !decoded.is_empty(),
        "try_recv_decoded must deliver decoded frames asynchronously without flush() (got {} total, {} via try_recv_decoded)",
        decoded.len(),
        polled_via_try_recv
    );
    assert_eq!(decoded[0].sequence, 0);
    assert!(decoded[0].is_keyframe);
    assert!(decoded[0].validate().is_ok());
    assert!(decoded[0].data.iter().any(|&b| b != 0));

    // Flushing drains any remaining in-flight frame and clears pending state.
    decoded.extend(decoder.flush().expect("clean flush after async drain"));
    assert_eq!(decoded.len(), 4);
    for (idx, frame) in decoded.iter().enumerate() {
        assert_eq!(frame.sequence, idx as u64);
    }
    assert!(!decoder.has_pending_frames());
}

#[test]
fn ffmpeg_decoder_rejects_fake_backend() {
    assert_send::<FfmpegH264Decoder>();

    let cfg = base_decoder_config(DecoderSelectionPolicy::Manual(DecoderBackendKind::Fake));
    let err = FfmpegH264Decoder::new(cfg.clone())
        .expect_err("FfmpegH264Decoder::new must reject Manual(Fake)");
    assert!(matches!(err, MediaError::NoSuitableBackend { .. }));

    let err2 = FfmpegH264Decoder::with_backend(DecoderBackendKind::Fake, cfg)
        .expect_err("FfmpegH264Decoder::with_backend must reject Fake");
    assert!(matches!(err2, MediaError::NoSuitableBackend { .. }));

    let err3 = probe_ffmpeg_decoder_usable(DecoderBackendKind::Fake)
        .expect_err("probe_ffmpeg_decoder_usable must reject Fake");
    assert!(matches!(err3, MediaError::NoSuitableBackend { .. }));
}

#[test]
fn probe_ffmpeg_decoder_usable_accepts_software_when_ffmpeg_is_installed() {
    let caps = probe_ffmpeg_encoders();
    if caps.available_backends.is_empty() {
        return;
    }
    probe_ffmpeg_decoder_usable(DecoderBackendKind::SoftwareH264)
        .expect("software H.264 probe should succeed when ffmpeg is available");
}

#[test]
fn ffmpeg_h264_decoder_live_roundtrip_auto_hardware_first_and_software_only() {
    let caps = probe_ffmpeg_encoders();
    if !caps
        .available_backends
        .contains(&EncoderBackendKind::SoftwareX264)
    {
        // Gracefully pass on hosts without ffmpeg/libx264 installed.
        return;
    }

    let dims = VideoDimensions::new(320, 180).expect("valid 320x180");
    let expected_bytes = PixelFormat::Bgra8
        .bytes_per_frame(dims.width, dims.height)
        .expect("320x180 bgra");
    assert_eq!(expected_bytes, 320 * 180 * 4);

    let enc_cfg = EncoderConfig {
        dimensions: dims,
        fps: 30,
        bitrate_kbps: 800,
        keyframe_interval: 30,
        input_format: PixelFormat::Bgra8,
        vaapi_device: None,
    };

    let mut encoder = FfmpegH264Encoder::new(EncoderBackendKind::SoftwareX264, enc_cfg)
        .expect("start libx264 encoder");
    let mut encoded_packets = Vec::new();
    for seq in 0u64..10 {
        let raw = synthetic_raw_frame(
            seq,
            dims,
            PixelFormat::Bgra8,
            seq * 33_333,
            seq * 33_333 + 1_500,
        );
        encoded_packets.extend(encoder.encode(&raw).expect("encode frame"));
    }
    encoded_packets.extend(encoder.finish().expect("finish encoder"));
    assert_eq!(encoded_packets.len(), 10, "expected 10 encoded packets");
    assert!(encoded_packets[0].is_keyframe, "first packet must be IDR");

    let hwaccels = probe_ffmpeg_hwaccels();

    for policy in [
        DecoderSelectionPolicy::AutoHardwareFirst,
        DecoderSelectionPolicy::SoftwareOnly,
    ] {
        let dec_cfg = DecoderConfig {
            dimensions: dims,
            output_format: PixelFormat::Bgra8,
            policy,
        };
        let mut decoder = FfmpegH264Decoder::new(dec_cfg)
            .unwrap_or_else(|e| panic!("failed to create decoder for policy {policy:?}: {e}"));

        match policy {
            DecoderSelectionPolicy::SoftwareOnly => {
                assert_eq!(decoder.backend(), DecoderBackendKind::SoftwareH264);
                assert!(!decoder.is_hardware());
            }
            DecoderSelectionPolicy::AutoHardwareFirst => {
                if cfg!(target_os = "macos") && hwaccels.contains(&DecoderBackendKind::VideoToolbox)
                {
                    assert_eq!(decoder.backend(), DecoderBackendKind::VideoToolbox);
                    assert!(decoder.is_hardware());
                }
            }
            DecoderSelectionPolicy::Manual(_) => unreachable!(),
        }

        // Pre-IDR P-frame must be ignored cleanly without desynchronizing FIFO metadata
        let pre_idr = EncodedPacket {
            sequence: 999,
            codec: Codec::H264,
            backend: EncoderBackendKind::SoftwareX264,
            is_keyframe: false,
            capture_start_us: 0,
            capture_done_us: 0,
            encode_start_us: 0,
            encode_done_us: 0,
            payload: vec![0x00, 0x00, 0x00, 0x01, 0x41, 0x9A, 0x24],
        };
        assert!(decoder
            .decode(&pre_idr)
            .expect("pre-IDR P-frame ignored")
            .is_empty());

        let mut decoded_frames = Vec::new();
        for pkt in &encoded_packets {
            decoded_frames.extend(
                decoder
                    .decode(pkt)
                    .unwrap_or_else(|e| panic!("decode failed on seq {}: {e}", pkt.sequence)),
            );
        }
        decoded_frames.extend(decoder.flush().expect("flush decoder"));

        // Second flush is idempotent
        assert!(decoder.flush().expect("second flush").is_empty());
        // Decoding after flush must return an error cleanly
        assert!(decoder.decode(&encoded_packets[0]).is_err());

        assert_eq!(
            decoded_frames.len(),
            10,
            "expected 10 decoded frames for policy {policy:?}"
        );

        for (idx, frame) in decoded_frames.iter().enumerate() {
            assert!(frame.validate().is_ok());
            assert_eq!(frame.sequence, idx as u64);
            assert_eq!(frame.dimensions, dims);
            assert_eq!(frame.pixel_format, PixelFormat::Bgra8);
            assert_eq!(frame.backend, decoder.backend());
            assert_eq!(frame.is_keyframe, idx == 0);
            assert_eq!(frame.data.len(), expected_bytes);
            assert!(
                frame.data.iter().any(|&b| b != 0),
                "decoded frame {idx} should have non-zero pixel data"
            );
            assert_eq!(frame.capture_duration_us(), 1_500);
            assert!(frame.decode_done_us >= frame.decode_start_us);
            assert_eq!(
                frame.decode_duration_us(),
                frame.decode_done_us - frame.decode_start_us
            );
        }
    }
}
