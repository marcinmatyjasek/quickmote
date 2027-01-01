//! Quickmote CLI and session orchestration library: QUIC video host streamer, client receiver,
//! remote input pipe & injector integration, frame sinks, loopback video benchmark, and
//! click-to-display latency benchmark.

pub mod apps_cli;
pub mod cli;
pub mod error;
pub mod format;
pub mod input_pipe;
pub mod m4_bench;
pub mod m5_verify;
pub mod m6_mvp;
pub mod runner;
pub mod sink;
mod viewer_clipboard;

pub use apps_cli::{
    bump_policy_generation, capability_matrix_for_macos_version, detect_host_capability_matrix,
    detect_live_host_lock_state, load_workspace_store, lock_state_as_str,
    normalize_macos_ioreg_console_users, parse_macos_product_version, read_policy_generation,
    run_access_cli, run_apps_cli, run_apps_cli_async, save_workspace_store,
    scan_app_catalog_in_dirs, scan_local_app_catalog, validate_launch_arguments,
    ACCESS_POLICY_FILE, POLICY_GENERATION_FILE, TLV_APPS_REQ_CATALOG, TLV_APPS_REQ_LAUNCH,
    TLV_APPS_REQ_WINDOWS, TLV_APPS_RESP_ERROR, WORKSPACES_FILE,
};
pub use cli::{
    help_text, parse_args, recommended_bitrate_kbps, version_text, AccessAction, AccessCheckKind,
    AccessCliConfig, AppInputModeChoice, AppsAction, AppsCliConfig, AppsLaunchPolicyChoice,
    CliAction, ClickLatencyBenchConfig, ClientCliConfig, CompareRustDeskConfig, ConnectCliConfig,
    CursorModeChoice, DecoderChoice, DevicesAction, DevicesCliConfig, DiagnosticsCliConfig,
    DisconnectCliConfig, EncoderChoice, HostCliConfig, HostSourceChoice, InputBackendChoice,
    InputInjectorChoice, InputModeChoice, LoopbackBenchConfig, M4MatrixBenchConfig, OutputFormat,
    PairAction, PairCliConfig, PortalSourceChoice, RenderSinkChoice, ResolutionScaleChoice,
    StatusCliConfig, VerifyMacOsConfig, VerifyMvpConfig, ViewerLang, WakeCliConfig,
    WaylandBackendChoice,
};
pub use error::M2Error;
pub use format::{
    format_click_latency_report, render_click_latency_report_json,
    render_click_latency_report_text, render_host_report_json, render_host_report_text,
    render_m2_report_json, render_m2_report_text,
};
pub use input_pipe::{
    encode_viewer_input, read_next_viewer_input, translate_linux_viewer_input,
    translate_viewer_input, InputPipeDecoder, TranslatedViewerInput, ViewerInputMessage,
    PIPE_INPUT_HEADER_BYTES, PIPE_INPUT_POINTER_PAYLOAD_BYTES,
    PIPE_INPUT_TOUCHPAD_MAX_PAYLOAD_BYTES, PIPE_INPUT_TOUCHPAD_MIN_PAYLOAD_BYTES,
    PIPE_MAGIC_INPUT_EVENT, PIPE_MAGIC_INPUT_POINTER, PIPE_MAGIC_INPUT_TOUCHPAD,
    PIPE_MAX_INPUT_EVENT_PAYLOAD_BYTES,
};
pub use m4_bench::{
    compare_quickmote_vs_rustdesk, format_m4_matrix_json, format_m4_matrix_report,
    format_m4_matrix_text, format_rustdesk_comparison_json, format_rustdesk_comparison_report,
    format_rustdesk_comparison_text, parse_quickmote_comparison_input_json,
    parse_rustdesk_measurement_json, render_rustdesk_measurement_json, run_compare_rustdesk,
    run_m4_matrix_bench, rustdesk_measurement_template, CleanBaselineScenarioReport,
    ConcurrentBulkTransferScenarioReport, M4MatrixBenchReport, PacketLossScenarioReport,
    QuickmoteComparisonInput, ReducedBandwidthScenarioReport, RustDeskComparisonReport,
    RustDeskConfigRecord, RustDeskMeasurement,
};
pub use m5_verify::{
    format_m5_verify_report, parse_mac_capture_probe_json, render_m5_verify_json,
    render_m5_verify_text, run_m5_input_translation_checks, run_verify_macos,
    M5InputTranslationChecks, M5QuicLoopbackSummary, M5VerifyReport, MacOsLiveBenchMetrics,
};
pub use m6_mvp::{
    format_m6_verify_report, render_m6_verify_json, render_m6_verify_text, resolve_connect_target,
    run_connect_cli, run_devices_cli, run_devices_cli_with_peers, run_diagnostics_cli,
    run_disconnect_cli, run_disconnect_cli_with_hooks, run_pair_cli, run_pair_cli_async,
    run_status_cli, run_verify_mvp, run_wake_cli, ActiveSessionRecord, ActiveSessionRegistry,
    M6BidirectionalReadinessChecks, M6ClipboardSyncChecks, M6PerformanceAndResourcesSummary,
    M6ReconnectAndRestoreChecks, M6TrustAndPairingChecks, M6VerifyReport, ResolvedConnectTarget,
    TailscaleReachability,
};
pub use runner::{
    build_decoder, build_decoder_with_format, build_decoder_with_format_and_codec, build_encoder,
    current_platform_id, default_negotiation_offer, direct_encoded_gop_size, host_keyframe_interval,
    negotiation_offer,
    negotiation_offer_for_apps, negotiation_offer_for_codec, negotiation_offer_with_touchpad,
    parse_macos_source_display_id, parse_tailscale_peer_direct, preferred_wayland_capture_format,
    resolve_macos_capture_bounds, resolve_network_path_label, run_click_latency_bench,
    run_client_cli, run_client_passthrough_stream, run_client_stream, run_host_cli,
    run_host_encoded_stream_with_input, run_host_stream, run_host_stream_with_input,
    run_loopback_bench, should_fit_height_ultrawide_macos, should_use_native_h264_passthrough,
    BuiltEncoder, ClickLatencyBenchReport,
    HostRunReport, HostStreamRunParams, M2SessionReport, M3FunctionalChecks,
    ReactiveClickFrameSource, SCHEMA_VERSION,
};
pub use sink::{
    preferred_linux_gsk_renderer, resolve_linux_viewer_script, resolve_viewer_binary, FrameSink,
    HeadlessBenchSink,
    LinuxWindowSink, MacOsWindowSink, PipeViewerSink, ViewerTelemetry, PIPE_AUDIO_CODEC_OPUS,
    PIPE_AUDIO_HEADER_BYTES, PIPE_FRAME_SUBHEADER_BYTES, PIPE_H264_FLAG_HEVC,
    PIPE_H264_FLAG_KEYFRAME, PIPE_H264_SUBHEADER_BYTES, PIPE_MAGIC_AUDIO, PIPE_MAGIC_END_OF_STREAM,
    PIPE_MAGIC_FRAME, PIPE_MAGIC_H264, PIPE_MAGIC_TELEMETRY, PIPE_MAX_AUDIO_PAYLOAD_BYTES,
    PIPE_MAX_FRAME_PAYLOAD_BYTES, PIPE_MAX_H264_PAYLOAD_BYTES, PIPE_MAX_JSON_PAYLOAD_BYTES,
};
