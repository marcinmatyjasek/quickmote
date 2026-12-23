use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use quickmote_cli::cli::{
    help_text, parse_args, recommended_bitrate_kbps, version_text, CliAction, DecoderChoice,
    EncoderChoice, HostSourceChoice, InputBackendChoice, InputInjectorChoice, InputModeChoice,
    OutputFormat, PortalSourceChoice, RenderSinkChoice, ViewerLang, WaylandBackendChoice,
};
use quickmote_cli::error::M2Error;
use quickmote_media::Codec;

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

#[test]
fn developer_guide_session_and_benchmark_examples_parse_without_running_them() {
    let mut commands = std::collections::BTreeSet::new();
    let readme = include_str!("../../../README.md");
    assert!(readme.contains("(docs/development.md)"));
    assert!(!readme.contains("cargo run"));
    for line in include_str!("../../../docs/development.md").lines() {
        for command in line.split(" && ") {
            let Some((_, args)) = command.split_once("-p quickmote-cli -- ") else {
                continue;
            };
            let args = args
                .split_whitespace()
                .map(|arg| match arg {
                    "<ip>:4433" | "<mac-tailscale-ip>:4433" | "<ubuntu-tailscale-ip>:4433" => {
                        "127.0.0.1:4433".to_owned()
                    }
                    "<sha256-hex>" => "ab".repeat(32),
                    _ => arg.to_owned(),
                })
                .collect::<Vec<_>>();
            parse_args(&args).unwrap_or_else(|error| panic!("{command}\n{error}"));
            commands.insert(args[0].clone());
        }
    }
    for required in [
        "host",
        "client",
        "pair",
        "connect",
        "loopback-bench",
        "click-latency-bench",
    ] {
        assert!(
            commands.contains(required),
            "missing developer guide example for {required}"
        );
    }
}

#[test]
fn help_and_version_flags_work() {
    assert_eq!(parse_args(&s(&["--help"])).unwrap(), CliAction::Help);
    assert_eq!(parse_args(&s(&["-h"])).unwrap(), CliAction::Help);
    assert_eq!(parse_args(&s(&["--version"])).unwrap(), CliAction::Version);
    assert_eq!(parse_args(&s(&["-V"])).unwrap(), CliAction::Version);

    let help = help_text();
    for token in [
        "host",
        "client",
        "loopback-bench",
        "click-latency-bench",
        "--bind",
        "--connect",
        "--allow-loopback",
        "--fingerprint",
        "--render",
        "--lang",
        "--input-backend",
        "--input-mode",
        "--no-input",
        "--clicks",
    ] {
        assert!(help.contains(token), "help_text missing `{token}`");
    }
    assert!(version_text().starts_with("quickmote-cli "));
}

#[test]
fn missing_or_unknown_subcommand_returns_cli_error() {
    assert!(matches!(parse_args(&[]), Err(M2Error::Cli(_))));
    assert!(matches!(parse_args(&s(&["bogus"])), Err(M2Error::Cli(_))));
}

#[test]
fn host_subcommand_parses_defaults_and_all_flags() {
    // Missing --bind must fail
    assert!(matches!(parse_args(&s(&["host"])), Err(M2Error::Cli(_))));

    let action = parse_args(&s(&["host", "--bind", "127.0.0.1:4433"])).unwrap();
    let CliAction::Host(cfg) = action else {
        panic!("expected CliAction::Host");
    };
    assert_eq!(
        cfg.bind,
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4433)
    );
    assert!(!cfg.allow_loopback);
    assert_eq!(cfg.source, HostSourceChoice::Auto);
    assert_eq!(cfg.wayland_backend, WaylandBackendChoice::Auto);
    assert!(!cfg.unattended);
    assert_eq!(cfg.portal_source, PortalSourceChoice::Monitor);
    assert_eq!(cfg.encoder, EncoderChoice::Auto);
    assert_eq!(cfg.width, 1280);
    assert_eq!(cfg.height, 720);
    assert_eq!(cfg.fps, 60);
    assert_eq!(cfg.bitrate_kbps, 12_000);
    assert_eq!(cfg.frames, 0);
    assert!(!cfg.pace_realtime);
    assert_eq!(cfg.input, InputInjectorChoice::Auto);
    assert_eq!(cfg.input_backend, InputBackendChoice::Auto);
    assert_eq!(cfg.output_format, OutputFormat::Text);
    assert!(help_text().contains("default: 12000"));

    let full = parse_args(&s(&[
        "host",
        "--bind",
        "127.0.0.1:5001",
        "--allow-loopback",
        "--source",
        "wayland",
        "--wayland-backend",
        "mutter",
        "--unattended",
        "--portal-source",
        "virtual",
        "--encoder",
        "x264",
        "--width",
        "1920",
        "--height",
        "1080",
        "--fps",
        "30",
        "--bitrate-kbps",
        "8000",
        "--frames",
        "120",
        "--pace-realtime",
        "--input",
        "wayland",
        "--input-backend",
        "portal",
        "--json",
    ]))
    .unwrap();
    let CliAction::Host(cfg) = full else {
        panic!("expected CliAction::Host");
    };
    assert!(cfg.allow_loopback);
    assert_eq!(cfg.source, HostSourceChoice::Wayland);
    assert_eq!(cfg.wayland_backend, WaylandBackendChoice::Mutter);
    assert!(cfg.unattended);
    assert_eq!(cfg.portal_source, PortalSourceChoice::Virtual);
    assert_eq!(cfg.encoder, EncoderChoice::X264);
    assert_eq!(cfg.width, 1920);
    assert_eq!(cfg.height, 1080);
    assert_eq!(cfg.fps, 30);
    assert_eq!(cfg.bitrate_kbps, 8000);
    assert_eq!(cfg.frames, 120);
    assert!(cfg.pace_realtime);
    assert_eq!(cfg.input, InputInjectorChoice::Wayland);
    assert_eq!(cfg.input_backend, InputBackendChoice::Portal);
    assert_eq!(cfg.output_format, OutputFormat::Json);
}

#[test]
fn client_subcommand_parses_defaults_fingerprint_and_viewer_options() {
    // Missing --connect must fail
    assert!(matches!(parse_args(&s(&["client"])), Err(M2Error::Cli(_))));

    let hex_fp = "00".repeat(32);
    let action = parse_args(&s(&[
        "client",
        "--connect",
        "127.0.0.1:4433",
        "--allow-loopback",
        "--fingerprint",
        &hex_fp,
        "--decoder",
        "videotoolbox",
        "--render",
        "macos-window",
        "--viewer-bin",
        "QuickmoteViewer",
        "--lang",
        "pl",
        "--max-frames",
        "45",
        "--json",
    ]))
    .unwrap();

    let CliAction::Client(cfg) = action else {
        panic!("expected CliAction::Client");
    };
    assert_eq!(
        cfg.connect,
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4433)
    );
    assert!(cfg.allow_loopback);
    assert!(cfg.fingerprint.is_some());
    assert_eq!(cfg.decoder, DecoderChoice::VideoToolbox);
    assert_eq!(cfg.render, RenderSinkChoice::MacOsWindow);
    assert_eq!(cfg.viewer_bin, Some(PathBuf::from("QuickmoteViewer")));
    assert_eq!(cfg.lang, ViewerLang::Pl);
    assert_eq!(cfg.max_frames, 45);
    assert!(cfg.enable_input);
    assert_eq!(cfg.input_mode, InputModeChoice::AutoTranslate);
    assert_eq!(cfg.output_format, OutputFormat::Json);

    // Explicit --no-input and --input-mode physical
    let no_input = parse_args(&s(&[
        "client",
        "--connect",
        "127.0.0.1:4433",
        "--no-input",
        "--input-mode",
        "physical",
    ]))
    .unwrap();
    let CliAction::Client(no_input_cfg) = no_input else {
        panic!("expected CliAction::Client");
    };
    assert!(!no_input_cfg.enable_input);
    assert_eq!(no_input_cfg.input_mode, InputModeChoice::Physical);

    // Conflicting --input and --no-input rejected
    assert!(matches!(
        parse_args(&s(&[
            "client",
            "--connect",
            "127.0.0.1:4433",
            "--input",
            "--no-input"
        ])),
        Err(M2Error::Cli(_))
    ));

    // Invalid fingerprint fails
    assert!(matches!(
        parse_args(&s(&[
            "client",
            "--connect",
            "127.0.0.1:4433",
            "--fingerprint",
            "not-valid-hex"
        ])),
        Err(M2Error::Cli(_))
    ));
}

#[test]
fn loopback_bench_subcommand_parses_defaults_and_rejects_conflicting_flags() {
    let action = parse_args(&s(&["loopback-bench"])).unwrap();
    let CliAction::LoopbackBench(cfg) = action else {
        panic!("expected CliAction::LoopbackBench");
    };
    assert_eq!(cfg.width, 640);
    assert_eq!(cfg.height, 360);
    assert_eq!(cfg.fps, 60);
    assert_eq!(cfg.bitrate_kbps, 4000);
    assert_eq!(cfg.frames, 30);
    assert_eq!(cfg.encoder, EncoderChoice::Auto);
    assert_eq!(cfg.decoder, DecoderChoice::Auto);
    assert!(!cfg.pace_realtime);
    assert_eq!(cfg.output_format, OutputFormat::Text);

    let custom = parse_args(&s(&[
        "loopback-bench",
        "--width",
        "320",
        "--height",
        "180",
        "--fps",
        "30",
        "--bitrate-kbps",
        "1500",
        "--frames",
        "15",
        "--encoder",
        "fake",
        "--decoder",
        "fake",
        "--pace-realtime",
        "--json",
    ]))
    .unwrap();
    let CliAction::LoopbackBench(cfg) = custom else {
        panic!("expected CliAction::LoopbackBench");
    };
    assert_eq!(cfg.width, 320);
    assert_eq!(cfg.height, 180);
    assert_eq!(cfg.fps, 30);
    assert_eq!(cfg.bitrate_kbps, 1500);
    assert_eq!(cfg.frames, 15);
    assert_eq!(cfg.encoder, EncoderChoice::Fake);
    assert_eq!(cfg.decoder, DecoderChoice::Fake);
    assert!(cfg.pace_realtime);
    assert_eq!(cfg.output_format, OutputFormat::Json);

    // Zero frames rejected in loopback-bench
    assert!(matches!(
        parse_args(&s(&["loopback-bench", "--frames", "0"])),
        Err(M2Error::Cli(_))
    ));
    // Conflicting --text and --json rejected
    assert!(matches!(
        parse_args(&s(&["loopback-bench", "--text", "--json"])),
        Err(M2Error::Cli(_))
    ));
}

#[test]
fn click_latency_bench_subcommand_parses_loopback_remote_and_validation_rules() {
    // Defaults
    let action = parse_args(&s(&["click-latency-bench"])).unwrap();
    let CliAction::ClickLatencyBench(cfg) = action else {
        panic!("expected CliAction::ClickLatencyBench");
    };
    assert_eq!(cfg.width, 1280);
    assert_eq!(cfg.height, 720);
    assert_eq!(cfg.fps, 60);
    assert_eq!(cfg.clicks, 20);
    assert_eq!(cfg.encoder, EncoderChoice::Auto);
    assert_eq!(cfg.decoder, DecoderChoice::Auto);
    assert_eq!(cfg.bitrate_kbps, 6000);
    assert_eq!(cfg.timeout_ms, 1000);
    assert!((cfg.color_threshold - 80.0).abs() < f64::EPSILON);
    assert!(!cfg.pace_realtime);
    assert_eq!(cfg.connect, None);
    assert_eq!(cfg.fingerprint, None);
    assert!(!cfg.allow_loopback);
    assert_eq!(cfg.output_format, OutputFormat::Text);

    // Remote mode with --connect requires --fingerprint
    assert!(matches!(
        parse_args(&s(&[
            "click-latency-bench",
            "--connect",
            "127.0.0.1:4433",
            "--allow-loopback"
        ])),
        Err(M2Error::Cli(_))
    ));

    // Full remote flags succeed
    let hex_fp = "ab".repeat(32);
    let remote = parse_args(&s(&[
        "click-latency-bench",
        "--width",
        "640",
        "--height",
        "360",
        "--fps",
        "30",
        "--clicks",
        "12",
        "--encoder",
        "x264",
        "--decoder",
        "software",
        "--bitrate-kbps",
        "3000",
        "--timeout-ms",
        "1500",
        "--color-threshold",
        "65.5",
        "--pace-realtime",
        "--connect",
        "127.0.0.1:4433",
        "--fingerprint",
        &hex_fp,
        "--allow-loopback",
        "--json",
    ]))
    .unwrap();
    let CliAction::ClickLatencyBench(cfg) = remote else {
        panic!("expected CliAction::ClickLatencyBench");
    };
    assert_eq!(cfg.width, 640);
    assert_eq!(cfg.height, 360);
    assert_eq!(cfg.fps, 30);
    assert_eq!(cfg.clicks, 12);
    assert_eq!(cfg.encoder, EncoderChoice::X264);
    assert_eq!(cfg.decoder, DecoderChoice::Software);
    assert_eq!(cfg.bitrate_kbps, 3000);
    assert_eq!(cfg.timeout_ms, 1500);
    assert!((cfg.color_threshold - 65.5).abs() < f64::EPSILON);
    assert!(cfg.pace_realtime);
    assert_eq!(
        cfg.connect,
        Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4433))
    );
    assert!(cfg.fingerprint.is_some());
    assert!(cfg.allow_loopback);
    assert_eq!(cfg.output_format, OutputFormat::Json);

    // Zero clicks, zero timeout, non-positive threshold rejected
    assert!(matches!(
        parse_args(&s(&["click-latency-bench", "--clicks", "0"])),
        Err(M2Error::Cli(_))
    ));
    assert!(matches!(
        parse_args(&s(&["click-latency-bench", "--timeout-ms", "0"])),
        Err(M2Error::Cli(_))
    ));
    assert!(matches!(
        parse_args(&s(&["click-latency-bench", "--color-threshold", "0"])),
        Err(M2Error::Cli(_))
    ));
}

#[test]
fn host_and_client_parse_idle_timeout_secs_defaults_zero_and_custom() {
    let default_host = parse_args(&s(&["host", "--bind", "127.0.0.1:4433"])).unwrap();
    let CliAction::Host(host_cfg) = default_host else {
        panic!("expected CliAction::Host");
    };
    assert_eq!(host_cfg.idle_timeout_secs, 120);

    let unlimited_host = parse_args(&s(&[
        "host",
        "--bind",
        "127.0.0.1:4433",
        "--idle-timeout-secs",
        "0",
    ]))
    .unwrap();
    let CliAction::Host(host_unlimited_cfg) = unlimited_host else {
        panic!("expected CliAction::Host");
    };
    assert_eq!(host_unlimited_cfg.idle_timeout_secs, 0);

    let default_client = parse_args(&s(&["client", "--connect", "127.0.0.1:4433"])).unwrap();
    let CliAction::Client(client_cfg) = default_client else {
        panic!("expected CliAction::Client");
    };
    assert_eq!(client_cfg.idle_timeout_secs, 120);

    let custom_client = parse_args(&s(&[
        "client",
        "--connect",
        "127.0.0.1:4433",
        "--idle-timeout-secs",
        "300",
    ]))
    .unwrap();
    let CliAction::Client(client_custom_cfg) = custom_client else {
        panic!("expected CliAction::Client");
    };
    assert_eq!(client_custom_cfg.idle_timeout_secs, 300);

    assert!(matches!(
        parse_args(&s(&[
            "host",
            "--bind",
            "127.0.0.1:4433",
            "--idle-timeout-secs",
            "abc",
        ])),
        Err(M2Error::Cli(_))
    ));
    assert!(matches!(
        parse_args(&s(&[
            "client",
            "--connect",
            "127.0.0.1:4433",
            "--idle-timeout-secs",
            "-5",
        ])),
        Err(M2Error::Cli(_))
    ));
}

#[test]
fn m5_cli_options_parse_macos_host_linux_window_and_verify_macos() {
    let host_action = parse_args(&s(&[
        "host",
        "--bind",
        "127.0.0.1:4433",
        "--allow-loopback",
        "--source",
        "macos",
        "--input",
        "macos",
        "--encoder",
        "videotoolbox",
    ]))
    .unwrap();
    let CliAction::Host(host_cfg) = host_action else {
        panic!("expected CliAction::Host");
    };
    assert_eq!(host_cfg.source, HostSourceChoice::MacOs);
    assert_eq!(host_cfg.input, InputInjectorChoice::MacOs);
    assert_eq!(host_cfg.encoder, EncoderChoice::VideoToolbox);
    assert!(!host_cfg.explicit_dimensions);
    assert_eq!(host_cfg.display_id, None);

    let host_explicit_action = parse_args(&s(&[
        "host",
        "--bind",
        "127.0.0.1:4433",
        "--allow-loopback",
        "--source",
        "macos",
        "--width",
        "3440",
        "--height",
        "1440",
        "--display",
        "42",
    ]))
    .unwrap();
    let CliAction::Host(host_explicit) = host_explicit_action else {
        panic!("expected CliAction::Host");
    };
    assert!(host_explicit.explicit_dimensions);
    assert_eq!(host_explicit.width, 3440);
    assert_eq!(host_explicit.height, 1440);
    assert_eq!(host_explicit.display_id, Some(42));
    assert_eq!(host_explicit.cursor, quickmote_cli::CursorModeChoice::Local);

    let host_embedded_cursor = parse_args(&s(&[
        "host",
        "--bind",
        "127.0.0.1:4433",
        "--allow-loopback",
        "--cursor",
        "embedded",
    ]))
    .unwrap();
    let CliAction::Host(host_emb) = host_embedded_cursor else {
        panic!("expected CliAction::Host");
    };
    assert_eq!(host_emb.cursor, quickmote_cli::CursorModeChoice::Embedded);

    assert_eq!(
        quickmote_cli::parse_macos_source_display_id("macos-display-69733382 (3440x1440@1.0x)"),
        Some(69733382)
    );
    assert_eq!(
        quickmote_cli::parse_macos_source_display_id("wayland-monitor-0"),
        None
    );

    let client_action = parse_args(&s(&[
        "client",
        "--connect",
        "127.0.0.1:4433",
        "--allow-loopback",
        "--render",
        "linux-window",
        "--lang",
        "pl",
        "--input-mode",
        "auto-translate",
    ]))
    .unwrap();
    let CliAction::Client(client_cfg) = client_action else {
        panic!("expected CliAction::Client");
    };
    assert_eq!(client_cfg.render, RenderSinkChoice::LinuxWindow);
    assert_eq!(client_cfg.lang, ViewerLang::Pl);

    let verify_default = parse_args(&s(&["verify-macos"])).unwrap();
    let CliAction::VerifyMacOs(vcfg) = verify_default else {
        panic!("expected CliAction::VerifyMacOs");
    };
    assert_eq!(vcfg.width, 1280);
    assert_eq!(vcfg.height, 720);
    assert_eq!(vcfg.fps, 60);
    assert_eq!(vcfg.frames, 30);
    assert_eq!(vcfg.clicks, 10);
    assert_eq!(vcfg.output_format, OutputFormat::Text);

    let verify_custom = parse_args(&s(&[
        "verify-macos",
        "--width",
        "640",
        "--height",
        "360",
        "--fps",
        "30",
        "--frames",
        "10",
        "--clicks",
        "5",
        "--bitrate-kbps",
        "4000",
        "--pace-realtime",
        "--json",
    ]))
    .unwrap();
    let CliAction::VerifyMacOs(vcustom) = verify_custom else {
        panic!("expected CliAction::VerifyMacOs");
    };
    assert_eq!(vcustom.width, 640);
    assert_eq!(vcustom.height, 360);
    assert_eq!(vcustom.fps, 30);
    assert_eq!(vcustom.frames, 10);
    assert_eq!(vcustom.clicks, 5);
    assert_eq!(vcustom.bitrate_kbps, 4000);
    assert!(vcustom.pace_realtime);
    assert_eq!(vcustom.output_format, OutputFormat::Json);

    let help = help_text();
    assert!(help.contains("verify-macos"));
    assert!(help.contains("linux-window"));
}

#[test]
fn recommended_bitrate_is_smooth_and_monotonic_without_2_3m_pixel_cliff() {
    let hevc_720p = recommended_bitrate_kbps(1280, 720, 60, Codec::Hevc);
    let hevc_1080p = recommended_bitrate_kbps(1920, 1080, 60, Codec::Hevc);
    let hevc_wuxga = recommended_bitrate_kbps(1920, 1200, 60, Codec::Hevc);
    let hevc_1440p = recommended_bitrate_kbps(2560, 1440, 60, Codec::Hevc);
    let hevc_5120 = recommended_bitrate_kbps(5120, 1440, 60, Codec::Hevc);
    let hevc_4k = recommended_bitrate_kbps(3840, 2160, 60, Codec::Hevc);

    assert_eq!(hevc_720p, 7_000);
    assert_eq!(hevc_1080p, 14_000);
    assert_eq!(hevc_1440p, 24_000);
    assert_eq!(hevc_5120, 46_000);
    assert_eq!(hevc_4k, 52_000);

    // 1920x1200 (2,304,000 px) must interpolate smoothly above 1080p (~15,429 kbps),
    // with no abrupt step cliff at 2.3M pixels.
    assert!(
        (15_000..=16_000).contains(&hevc_wuxga),
        "expected 1920x1200 HEVC @ 60fps near 15,400 kbps, got {hevc_wuxga}"
    );
    assert!(hevc_720p < hevc_1080p);
    assert!(hevc_1080p < hevc_wuxga);
    assert!(hevc_wuxga < hevc_1440p);
    assert!(hevc_1440p < hevc_5120);
    assert!(hevc_5120 < hevc_4k);

    // Verify continuity directly across the former 2.3M-pixel threshold.
    let just_below_2_3m = recommended_bitrate_kbps(2_300, 1_000, 60, Codec::Hevc);
    let just_above_2_3m = recommended_bitrate_kbps(1_920, 1_200, 60, Codec::Hevc);
    assert!(
        just_above_2_3m.saturating_sub(just_below_2_3m) <= 100,
        "bitrate jumped abruptly across 2.3M pixels: {just_below_2_3m} -> {just_above_2_3m}"
    );

    // Verify H.264 anchors and smooth monotonicity as well.
    let h264_720p = recommended_bitrate_kbps(1280, 720, 60, Codec::H264);
    let h264_1080p = recommended_bitrate_kbps(1920, 1080, 60, Codec::H264);
    let h264_wuxga = recommended_bitrate_kbps(1920, 1200, 60, Codec::H264);
    let h264_1440p = recommended_bitrate_kbps(2560, 1440, 60, Codec::H264);
    let h264_5120 = recommended_bitrate_kbps(5120, 1440, 60, Codec::H264);
    let h264_4k = recommended_bitrate_kbps(3840, 2160, 60, Codec::H264);

    assert_eq!(h264_720p, 10_000);
    assert_eq!(h264_1080p, 20_000);
    assert_eq!(h264_1440p, 32_000);
    assert_eq!(h264_5120, 52_000);
    assert_eq!(h264_4k, 60_000);
    assert!(h264_720p < h264_1080p);
    assert!(h264_1080p < h264_wuxga);
    assert!(h264_wuxga < h264_1440p);
    assert!(h264_1440p < h264_5120);
    assert!(h264_5120 < h264_4k);
    assert!(
        (21_000..=22_500).contains(&h264_wuxga),
        "expected 1920x1200 H.264 @ 60fps near 21,700 kbps, got {h264_wuxga}"
    );

    // Verify AV1 matches HEVC curve and FPS scaling stays clamped to 4,000..=90,000.
    assert_eq!(
        recommended_bitrate_kbps(1920, 1200, 60, Codec::Av1),
        hevc_wuxga
    );
    assert_eq!(recommended_bitrate_kbps(640, 360, 15, Codec::Hevc), 4_000);
    assert_eq!(
        recommended_bitrate_kbps(5120, 1440, 120, Codec::Hevc),
        90_000
    );
}

#[test]
fn client_and_connect_parse_preferred_dimensions_and_help_documents_them() {
    let help = help_text();
    assert!(help.contains("--preferred-width"));
    assert!(help.contains("--preferred-height"));

    // Defaults to 0x0 (unspecified)
    let client_default = parse_args(&s(&["client", "--connect", "127.0.0.1:4433"])).unwrap();
    let CliAction::Client(client_cfg) = client_default else {
        panic!("expected CliAction::Client");
    };
    assert_eq!(client_cfg.preferred_width, 0);
    assert_eq!(client_cfg.preferred_height, 0);

    let connect_default = parse_args(&s(&["connect", "ubuntu-box"])).unwrap();
    let CliAction::Connect(connect_cfg) = connect_default else {
        panic!("expected CliAction::Connect");
    };
    assert_eq!(connect_cfg.preferred_width, 0);
    assert_eq!(connect_cfg.preferred_height, 0);

    // Explicit values including 0
    let client_custom = parse_args(&s(&[
        "client",
        "--connect",
        "127.0.0.1:4433",
        "--preferred-width",
        "1920",
        "--preferred-height",
        "1200",
    ]))
    .unwrap();
    let CliAction::Client(client_custom_cfg) = client_custom else {
        panic!("expected CliAction::Client");
    };
    assert_eq!(client_custom_cfg.preferred_width, 1920);
    assert_eq!(client_custom_cfg.preferred_height, 1200);

    let connect_custom = parse_args(&s(&[
        "connect",
        "mac-host",
        "--preferred-width",
        "2560",
        "--preferred-height",
        "1440",
    ]))
    .unwrap();
    let CliAction::Connect(connect_custom_cfg) = connect_custom else {
        panic!("expected CliAction::Connect");
    };
    assert_eq!(connect_custom_cfg.preferred_width, 2560);
    assert_eq!(connect_custom_cfg.preferred_height, 1440);

    let connect_zero = parse_args(&s(&[
        "connect",
        "mac-host",
        "--preferred-width",
        "0",
        "--preferred-height",
        "0",
    ]))
    .unwrap();
    let CliAction::Connect(connect_zero_cfg) = connect_zero else {
        panic!("expected CliAction::Connect");
    };
    assert_eq!(connect_zero_cfg.preferred_width, 0);
    assert_eq!(connect_zero_cfg.preferred_height, 0);

    // Half-specified preferred dimensions rejected
    assert!(matches!(
        parse_args(&s(&[
            "client",
            "--connect",
            "127.0.0.1:4433",
            "--preferred-width",
            "1920",
        ])),
        Err(M2Error::Cli(_))
    ));
    assert!(matches!(
        parse_args(&s(&["connect", "mac-host", "--preferred-height", "1200"])),
        Err(M2Error::Cli(_))
    ));

    // Invalid values rejected
    assert!(matches!(
        parse_args(&s(&[
            "client",
            "--connect",
            "127.0.0.1:4433",
            "--preferred-width",
            "abc",
        ])),
        Err(M2Error::Cli(_))
    ));
    assert!(matches!(
        parse_args(&s(&["connect", "mac-host", "--preferred-height", "-100"])),
        Err(M2Error::Cli(_))
    ));
}
