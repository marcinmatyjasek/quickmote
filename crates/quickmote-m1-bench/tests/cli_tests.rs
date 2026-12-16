use std::fs;
use std::path::PathBuf;
use std::process::Command;

use quickmote_m1_bench::cli::{
    help_text, parse_args, version_text, CliCommand, EncoderChoice, OutputFormat,
    PortalSourceChoice, RunOptions, SourceChoice, VerifyOptions, WaylandBackendChoice,
};
use quickmote_media::{contains_keyframe, contains_parameter_sets};
use quickmote_probe::sanitize::{parse_json, JsonValue};

#[test]
fn parses_run_defaults_and_full_option_set() {
    assert_eq!(
        parse_args(["run"]),
        Ok(CliCommand::Run(RunOptions {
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
            profile: "default".to_string(),
            output_h264: None,
            output_format: OutputFormat::Text,
        }))
    );

    assert_eq!(
        parse_args([
            "run",
            "--source",
            "auto",
            "--encoder",
            "x264",
            "--width",
            "1920",
            "--height",
            "1080",
            "--fps",
            "30",
            "--frames",
            "120",
            "--bitrate-kbps",
            "8000",
            "--pace-realtime",
            "--unattended",
            "--portal-source",
            "virtual",
            "--wayland-backend",
            "mutter",
            "--profile",
            "headless-test",
            "--output-h264",
            "out.h264",
            "--json",
        ]),
        Ok(CliCommand::Run(RunOptions {
            source: SourceChoice::Auto,
            encoder: EncoderChoice::X264,
            width: 1920,
            height: 1080,
            fps: 30,
            frames: 120,
            bitrate_kbps: 8000,
            pace_realtime: true,
            unattended: true,
            portal_source: PortalSourceChoice::Virtual,
            wayland_backend: WaylandBackendChoice::Mutter,
            profile: "headless-test".to_string(),
            output_h264: Some(PathBuf::from("out.h264")),
            output_format: OutputFormat::Json,
        }))
    );

    assert_eq!(
        parse_args(["run", "--source", "wayland", "--encoder", "vaapi"]),
        Ok(CliCommand::Run(RunOptions {
            source: SourceChoice::Wayland,
            encoder: EncoderChoice::VaApi,
            ..RunOptions::default()
        }))
    );
    assert_eq!(
        parse_args(["run", "--source", "x11", "--encoder", "nvenc"]),
        Ok(CliCommand::Run(RunOptions {
            source: SourceChoice::X11,
            encoder: EncoderChoice::Nvenc,
            ..RunOptions::default()
        }))
    );
    assert_eq!(
        parse_args(["run", "--encoder", "videotoolbox", "--text"]),
        Ok(CliCommand::Run(RunOptions {
            encoder: EncoderChoice::VideoToolbox,
            output_format: OutputFormat::Text,
            ..RunOptions::default()
        }))
    );
    assert_eq!(
        parse_args(["run", "--encoder", "fake"]),
        Ok(CliCommand::Run(RunOptions {
            encoder: EncoderChoice::Fake,
            ..RunOptions::default()
        }))
    );
}

#[test]
fn parses_verify_ubuntu_help_version_and_rejects_invalid_args() {
    assert_eq!(
        parse_args(["verify-ubuntu"]),
        Ok(CliCommand::VerifyUbuntu(VerifyOptions {
            output_format: OutputFormat::Text,
            frames: 30,
        }))
    );
    assert_eq!(
        parse_args(["verify-ubuntu", "--json", "--frames", "15"]),
        Ok(CliCommand::VerifyUbuntu(VerifyOptions {
            output_format: OutputFormat::Json,
            frames: 15,
        }))
    );

    assert_eq!(parse_args(["-h"]), Ok(CliCommand::Help));
    assert_eq!(parse_args(["--help"]), Ok(CliCommand::Help));
    assert_eq!(parse_args(["run", "--help"]), Ok(CliCommand::Help));
    assert_eq!(parse_args(["verify-ubuntu", "-h"]), Ok(CliCommand::Help));
    assert_eq!(parse_args(["-V"]), Ok(CliCommand::Version));
    assert_eq!(parse_args(["--version"]), Ok(CliCommand::Version));
    assert!(help_text().contains("verify-ubuntu"));
    assert!(version_text().contains("quickmote-m1-bench"));

    // Invalid / conflicting cases
    assert!(parse_args(std::iter::empty::<&str>()).is_err());
    assert!(parse_args(["unknown"]).is_err());
    assert!(parse_args(["run", "--json", "--text"]).is_err());
    assert!(parse_args(["verify-ubuntu", "--text", "--json"]).is_err());
    assert!(parse_args(["run", "--source", "invalid"]).is_err());
    assert!(parse_args(["run", "--encoder", "vp9"]).is_err());
    assert!(parse_args(["run", "--width", "0"]).is_err());
    assert!(parse_args(["run", "--height", "abc"]).is_err());
    assert!(parse_args(["run", "--fps", "0"]).is_err());
    assert!(parse_args(["run", "--frames", "0"]).is_err());
    assert!(parse_args(["run", "--bitrate-kbps", "0"]).is_err());
    assert!(parse_args(["run", "--output-h264"]).is_err());
    assert!(parse_args(["run", "--portal-source", "invalid"]).is_err());
    assert!(parse_args(["run", "--wayland-backend", "sway"]).is_err());
    assert!(parse_args(["run", "--profile", "   "]).is_err());
    assert!(parse_args(["run", "--bogus"]).is_err());
    assert!(parse_args(["verify-ubuntu", "--frames", "0"]).is_err());
    assert!(parse_args(["verify-ubuntu", "--bogus"]).is_err());
}

fn bench_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_quickmote-m1-bench"))
}

#[test]
fn binary_handles_help_version_invalid_args_and_synthetic_run() {
    let help = bench_bin().arg("--help").output().expect("run --help");
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("verify-ubuntu"));

    let version = bench_bin()
        .arg("--version")
        .output()
        .expect("run --version");
    assert!(version.status.success());
    assert!(String::from_utf8_lossy(&version.stdout).contains("quickmote-m1-bench"));

    let bad = bench_bin()
        .arg("--unknown-flag")
        .output()
        .expect("run bad flag");
    assert_eq!(bad.status.code(), Some(2));
    assert!(!bad.stderr.is_empty());

    let run_json = bench_bin()
        .args([
            "run",
            "--source",
            "synthetic",
            "--encoder",
            "fake",
            "--width",
            "64",
            "--height",
            "32",
            "--frames",
            "5",
            "--json",
        ])
        .output()
        .expect("run synthetic fake json");
    assert!(
        run_json.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&run_json.stderr)
    );
    let stdout = String::from_utf8(run_json.stdout).expect("utf8 stdout");
    let parsed = parse_json(&stdout).expect("CLI run --json must output valid RFC 8259 JSON");
    assert_eq!(
        parsed.get("source_kind").and_then(|v| v.as_str()),
        Some("synthetic")
    );
    assert_eq!(
        parsed.get("encoder_backend").and_then(|v| v.as_str()),
        Some("fake")
    );
    assert_eq!(
        parsed.get("valid_annex_b_stream").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        parsed
            .get("metrics")
            .and_then(|m| m.get("frames_encoded"))
            .and_then(|v| match v {
                JsonValue::Number(n) => Some(n.as_str()),
                _ => None,
            }),
        Some("5")
    );
}

#[test]
fn binary_writes_valid_annex_b_output_file_and_handles_platform_sources_honestly() {
    let out_path = std::env::temp_dir().join(format!(
        "quickmote-m1-bench-test-{}.h264",
        std::process::id()
    ));
    let _ = fs::remove_file(&out_path);

    let run_file = bench_bin()
        .args([
            "run",
            "--source",
            "synthetic",
            "--encoder",
            "fake",
            "--width",
            "64",
            "--height",
            "32",
            "--frames",
            "5",
            "--output-h264",
        ])
        .arg(&out_path)
        .arg("--text")
        .output()
        .expect("run synthetic with output-h264");
    assert!(
        run_file.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&run_file.stderr)
    );
    let h264_bytes = fs::read(&out_path).expect("output-h264 file should exist");
    let _ = fs::remove_file(&out_path);
    assert!(contains_parameter_sets(&h264_bytes));
    assert!(contains_keyframe(&h264_bytes));

    if cfg!(not(target_os = "linux")) {
        for linux_src in ["wayland", "x11"] {
            let err_run = bench_bin()
                .args([
                    "run",
                    "--source",
                    linux_src,
                    "--encoder",
                    "fake",
                    "--frames",
                    "3",
                ])
                .output()
                .expect("run linux source on non-linux");
            assert_eq!(err_run.status.code(), Some(1));
            let stderr = String::from_utf8_lossy(&err_run.stderr);
            assert!(
                stderr.contains("Linux"),
                "expected clear Linux error for {linux_src}, got: {stderr}"
            );
        }

        let auto_run = bench_bin()
            .args([
                "run",
                "--source",
                "auto",
                "--encoder",
                "fake",
                "--width",
                "64",
                "--height",
                "32",
                "--frames",
                "4",
                "--json",
            ])
            .output()
            .expect("run auto source on non-linux");
        assert!(auto_run.status.success());
        let auto_parsed = parse_json(&String::from_utf8(auto_run.stdout).unwrap())
            .expect("auto run json must be valid");
        assert_eq!(
            auto_parsed.get("source_kind").and_then(|v| v.as_str()),
            Some("synthetic")
        );
        let warnings = auto_parsed
            .get("warnings")
            .and_then(|v| v.as_array())
            .expect("warnings array expected");
        assert!(
            !warnings.is_empty(),
            "auto source on non-linux should emit a warning explaining synthetic fallback"
        );

        let verify = bench_bin()
            .args(["verify-ubuntu", "--json"])
            .output()
            .expect("run verify-ubuntu --json");
        assert!(verify.status.success());
        let verify_parsed = parse_json(&String::from_utf8(verify.stdout).unwrap())
            .expect("verify-ubuntu --json must output valid JSON");
        assert_eq!(
            verify_parsed.get("status").and_then(|v| v.as_str()),
            Some("UNVERIFIED")
        );
        let matrix = verify_parsed
            .get("matrix")
            .and_then(|v| v.as_array())
            .expect("matrix array expected");
        assert_eq!(matrix.len(), 5);
        assert!(matrix
            .iter()
            .all(|item| item.get("status").and_then(|v| v.as_str()) == Some("UNVERIFIED")));
    }
}

#[test]
fn binary_auto_encoder_falls_back_cleanly_to_usable_h264_backend() {
    if quickmote_media::probe_ffmpeg_encoders()
        .available_backends
        .is_empty()
    {
        return;
    }

    let auto_run = bench_bin()
        .args([
            "run",
            "--source",
            "synthetic",
            "--encoder",
            "auto",
            "--width",
            "320",
            "--height",
            "180",
            "--fps",
            "30",
            "--frames",
            "5",
            "--json",
        ])
        .output()
        .expect("run synthetic auto json");
    assert!(
        auto_run.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&auto_run.stderr)
    );
    let stdout = String::from_utf8(auto_run.stdout).expect("utf8 stdout");
    let parsed = parse_json(&stdout).expect("CLI run --encoder auto --json must emit valid JSON");
    assert_eq!(
        parsed.get("valid_annex_b_stream").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        parsed
            .get("metrics")
            .and_then(|m| m.get("frames_encoded"))
            .and_then(|v| match v {
                JsonValue::Number(n) => Some(n.as_str()),
                _ => None,
            }),
        Some("5")
    );
}
