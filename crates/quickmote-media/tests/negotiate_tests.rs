use quickmote_media::{
    Codec, CodecNegotiator, EncoderBackendKind, EncoderSelectionPolicy, HostEncoderCapabilities,
    MediaError,
};

#[test]
fn auto_hardware_first_prefers_vaapi_then_nvenc_then_videotoolbox() {
    let all_hw = HostEncoderCapabilities {
        available_backends: vec![
            EncoderBackendKind::SoftwareX264,
            EncoderBackendKind::VideoToolbox,
            EncoderBackendKind::Nvenc,
            EncoderBackendKind::VaApi,
        ],
        supported_codecs: vec![Codec::H264, Codec::Hevc],
    };

    let selected = CodecNegotiator::negotiate(
        &all_hw,
        &[Codec::H264],
        &EncoderSelectionPolicy::AutoHardwareFirst,
    )
    .expect("should select VA-API first");
    assert_eq!(selected.codec, Codec::H264);
    assert_eq!(selected.backend, EncoderBackendKind::VaApi);
    assert!(!selected.fallback_used);

    let nvenc_and_vt = HostEncoderCapabilities {
        available_backends: vec![
            EncoderBackendKind::SoftwareX264,
            EncoderBackendKind::VideoToolbox,
            EncoderBackendKind::Nvenc,
        ],
        supported_codecs: vec![Codec::H264],
    };
    let selected = CodecNegotiator::negotiate(
        &nvenc_and_vt,
        &[Codec::H264, Codec::Hevc],
        &EncoderSelectionPolicy::AutoHardwareFirst,
    )
    .expect("should select NVENC second");
    assert_eq!(selected.backend, EncoderBackendKind::Nvenc);
    assert!(!selected.fallback_used);

    let vt_only = HostEncoderCapabilities {
        available_backends: vec![
            EncoderBackendKind::SoftwareX264,
            EncoderBackendKind::VideoToolbox,
        ],
        supported_codecs: vec![Codec::H264],
    };
    let selected = CodecNegotiator::negotiate(
        &vt_only,
        &[Codec::H264],
        &EncoderSelectionPolicy::AutoHardwareFirst,
    )
    .expect("should select VideoToolbox third");
    assert_eq!(selected.backend, EncoderBackendKind::VideoToolbox);
    assert!(!selected.fallback_used);
}

#[test]
fn auto_hardware_first_falls_back_to_software_x264_with_explicit_flag() {
    let sw_only = HostEncoderCapabilities {
        available_backends: vec![EncoderBackendKind::SoftwareX264],
        supported_codecs: vec![Codec::H264],
    };

    let selected = CodecNegotiator::negotiate(
        &sw_only,
        &[Codec::H264],
        &EncoderSelectionPolicy::AutoHardwareFirst,
    )
    .expect("should fall back to software x264");
    assert_eq!(selected.codec, Codec::H264);
    assert_eq!(selected.backend, EncoderBackendKind::SoftwareX264);
    assert!(selected.fallback_used);
    assert!(
        selected.reason.to_lowercase().contains("fallback")
            || selected.reason.to_lowercase().contains("software"),
        "reason should explain software fallback: {}",
        selected.reason
    );
}

#[test]
fn hardware_only_rejects_software_fallback() {
    let sw_only = HostEncoderCapabilities {
        available_backends: vec![EncoderBackendKind::SoftwareX264],
        supported_codecs: vec![Codec::H264],
    };

    let err = CodecNegotiator::negotiate(
        &sw_only,
        &[Codec::H264],
        &EncoderSelectionPolicy::HardwareOnly,
    )
    .expect_err("hardware-only must fail without hardware backends");
    assert!(matches!(err, MediaError::NoSuitableBackend { .. }));
}

#[test]
fn disjoint_codecs_return_no_common_codec_error() {
    let host = HostEncoderCapabilities {
        available_backends: vec![EncoderBackendKind::VideoToolbox],
        supported_codecs: vec![Codec::H264, Codec::Hevc],
    };

    let err = CodecNegotiator::negotiate(
        &host,
        &[Codec::Av1],
        &EncoderSelectionPolicy::AutoHardwareFirst,
    )
    .expect_err("disjoint host/peer codecs must fail");

    assert_eq!(
        err,
        MediaError::NoCommonCodec {
            host_codecs: vec![Codec::H264, Codec::Hevc],
            peer_codecs: vec![Codec::Av1],
        }
    );
    assert!(err.to_string().contains("no common video codec"));
}

#[test]
fn manual_selection_validates_codec_intersection_and_backend_availability() {
    let host = HostEncoderCapabilities {
        available_backends: vec![
            EncoderBackendKind::VideoToolbox,
            EncoderBackendKind::SoftwareX264,
        ],
        supported_codecs: vec![Codec::H264, Codec::Hevc],
    };

    // Valid manual override to software x264
    let ok = CodecNegotiator::negotiate(
        &host,
        &[Codec::H264],
        &EncoderSelectionPolicy::Manual {
            codec: Codec::H264,
            backend: EncoderBackendKind::SoftwareX264,
        },
    )
    .expect("manual selection should succeed when supported");
    assert_eq!(ok.codec, Codec::H264);
    assert_eq!(ok.backend, EncoderBackendKind::SoftwareX264);
    assert!(!ok.fallback_used);

    // Peer does not support requested codec
    let peer_mismatch = CodecNegotiator::negotiate(
        &host,
        &[Codec::H264],
        &EncoderSelectionPolicy::Manual {
            codec: Codec::Hevc,
            backend: EncoderBackendKind::VideoToolbox,
        },
    )
    .expect_err("peer does not support HEVC");
    assert!(matches!(peer_mismatch, MediaError::NoCommonCodec { .. }));

    // Host lacks requested backend
    let missing_backend = CodecNegotiator::negotiate(
        &host,
        &[Codec::H264],
        &EncoderSelectionPolicy::Manual {
            codec: Codec::H264,
            backend: EncoderBackendKind::VaApi,
        },
    )
    .expect_err("host lacks VA-API");
    assert!(matches!(
        missing_backend,
        MediaError::NoSuitableBackend { .. }
    ));

    // Incompatible backend for codec: M1 backends are H.264-only and must reject HEVC
    for backend in [
        EncoderBackendKind::SoftwareX264,
        EncoderBackendKind::VideoToolbox,
    ] {
        let incompatible = CodecNegotiator::negotiate(
            &host,
            &[Codec::H264, Codec::Hevc],
            &EncoderSelectionPolicy::Manual {
                codec: Codec::Hevc,
                backend,
            },
        )
        .expect_err("H.264-only backend must reject HEVC manual selection");
        assert!(matches!(
            incompatible,
            MediaError::UnsupportedBackend { .. }
        ));
    }
}

#[test]
fn auto_hardware_first_with_probe_skips_failing_vaapi_and_selects_nvenc() {
    let caps = HostEncoderCapabilities {
        available_backends: vec![
            EncoderBackendKind::VaApi,
            EncoderBackendKind::Nvenc,
            EncoderBackendKind::VideoToolbox,
            EncoderBackendKind::SoftwareX264,
        ],
        supported_codecs: vec![Codec::H264],
    };

    let mut probed = Vec::new();
    let (selected, warnings) = CodecNegotiator::negotiate_with_probe(
        &caps,
        &[Codec::H264],
        &EncoderSelectionPolicy::AutoHardwareFirst,
        |backend| {
            probed.push(backend);
            match backend {
                EncoderBackendKind::VaApi => Err("vaInitialize failed (-1)".to_string()),
                EncoderBackendKind::Nvenc => Ok(()),
                other => panic!("unexpected probe of lower-priority backend {other}"),
            }
        },
    )
    .expect("should fall through from broken VA-API to working NVENC");

    assert_eq!(
        probed,
        vec![EncoderBackendKind::VaApi, EncoderBackendKind::Nvenc]
    );
    assert_eq!(selected.codec, Codec::H264);
    assert_eq!(selected.backend, EncoderBackendKind::Nvenc);
    assert!(!selected.fallback_used);
    assert!(selected.reason.contains("vaapi"));
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("vaapi"));
    assert!(warnings[0].contains("vaInitialize failed"));
}

#[test]
fn auto_hardware_first_with_probe_falls_back_to_software_x264_when_all_hardware_fail() {
    let caps = HostEncoderCapabilities {
        available_backends: vec![
            EncoderBackendKind::VaApi,
            EncoderBackendKind::Nvenc,
            EncoderBackendKind::SoftwareX264,
        ],
        supported_codecs: vec![Codec::H264],
    };

    let (selected, warnings) = CodecNegotiator::negotiate_with_probe(
        &caps,
        &[Codec::H264],
        &EncoderSelectionPolicy::AutoHardwareFirst,
        |backend| match backend {
            EncoderBackendKind::VaApi => Err("no VA-API driver".to_string()),
            EncoderBackendKind::Nvenc => Err("no NVIDIA GPU".to_string()),
            EncoderBackendKind::SoftwareX264 => Ok(()),
            other => panic!("unexpected backend {other}"),
        },
    )
    .expect("should fall back to software x264 when all hardware probes fail");

    assert_eq!(selected.codec, Codec::H264);
    assert_eq!(selected.backend, EncoderBackendKind::SoftwareX264);
    assert!(selected.fallback_used);
    assert!(selected.reason.contains("vaapi"));
    assert!(selected.reason.contains("nvenc"));
    assert_eq!(warnings.len(), 2);
}

#[test]
fn hardware_only_and_manual_with_probe_surface_runtime_probe_failures() {
    let caps = HostEncoderCapabilities {
        available_backends: vec![EncoderBackendKind::VaApi, EncoderBackendKind::SoftwareX264],
        supported_codecs: vec![Codec::H264],
    };

    let hw_err = CodecNegotiator::negotiate_with_probe(
        &caps,
        &[Codec::H264],
        &EncoderSelectionPolicy::HardwareOnly,
        |backend| match backend {
            EncoderBackendKind::VaApi => Err("vaInitialize failed".to_string()),
            other => panic!("hardware-only must not probe {other}"),
        },
    )
    .expect_err("hardware-only must fail when all hardware probes fail");
    assert!(matches!(hw_err, MediaError::NoSuitableBackend { .. }));
    assert!(hw_err.to_string().contains("vaInitialize failed"));

    let manual_err = CodecNegotiator::negotiate_with_probe(
        &caps,
        &[Codec::H264],
        &EncoderSelectionPolicy::Manual {
            codec: Codec::H264,
            backend: EncoderBackendKind::VaApi,
        },
        |_| Err("render node inaccessible".to_string()),
    )
    .expect_err("manual selection must fail when requested backend probe fails");
    assert!(matches!(manual_err, MediaError::NoSuitableBackend { .. }));
    assert!(manual_err.to_string().contains("render node inaccessible"));
}
