//! Desktop capture sources, Wayland ScreenCast portal `restore_token` lifecycle,
//! and Ubuntu M1 session-state modeling for Quickmote.

pub mod frame;
pub mod linux;
pub mod linux_isolated;
pub mod macos;
pub mod macos_matrix;
pub mod matrix;
pub mod portal;
pub mod synthetic;
pub mod token_store;
pub mod wayland_encoded;
pub mod wayland_live;

pub use frame::{
    CaptureError, CapturePixelFormat, CaptureSourceInfo, CaptureSourceKind, CapturedFrame,
    FrameSource,
};
pub use linux::{
    build_pipewire_gstreamer_plan, build_x11grab_ffmpeg_plan, select_linux_capture_strategy,
    CaptureCommandPlan, LinuxSessionContext,
};
pub use linux_isolated::{
    app_needs_user_systemd_runtime, build_app_scope_unit_name, build_pw_cli_null_sink_props,
    build_systemd_run_scope_args, build_x11_gst_pipeline_desc, encode_qmea_packet,
    isolated_audio_sink_name, parse_pactl_loaded_module_id, parse_pw_cli_node_id,
    parse_x11_encoded_control_line, IsolatedKioskConfig, IsolatedKioskSession,
    X11EncodedCaptureSource, X11EncodedReady, DEFAULT_ISOLATED_START_TIMEOUT_SECS,
    ENCODED_AUDIO_CODEC_OPUS, ENCODED_AUDIO_HEADER_BYTES, ENCODED_AUDIO_MAGIC,
    MAX_ENCODED_AUDIO_BYTES, MIN_ISOLATED_KIOSK_DIMENSION, X11_ENCODED_BRIDGE_SCRIPT,
};
pub use macos::{
    check_macos_app_state, encode_qmmc_frame, find_macos_app_window,
    find_macos_app_window_with_exclusions, parse_macos_capture_control_line,
    parse_macos_check_app_json, parse_macos_encoded_ready_line, parse_macos_find_window_json,
    parse_macos_terminate_app_json, read_next_qmmc_frame, resolve_macos_capture_binary,
    terminate_macos_app_gracefully, MacOsAppState, MacOsAppWindowTarget, MacOsCaptureConfig,
    MacOsCaptureReady, MacOsEncodedCaptureSource, MacOsEncodedConfig, MacOsEncodedReady,
    MacOsScreenCaptureSource, QMMC_HEADER_BYTES, QMMC_MAGIC, QMMC_MAX_PAYLOAD_BYTES,
};
pub use macos_matrix::{
    evaluate_macos_m5_matrix, M5ExperimentMatrix, M5ScenarioId, M5ScenarioResult,
    MacOsHostAuditSnapshot,
};
pub use matrix::{ExperimentStatus, M1ExperimentMatrix, M1ScenarioId, M1ScenarioResult};
pub use portal::{
    EstablishedPortalSession, GdbusPortalArgsBuilder, ParsedPortalStart, PersistMode,
    PortalBackend, PortalCursorMode, PortalSessionManager, PortalSessionRequest, PortalSourceType,
    PortalStartResponse,
};
pub use synthetic::{SyntheticFrameSource, SyntheticSourceConfig};
pub use token_store::{FileTokenStore, InMemoryTokenStore, RestoreTokenRecord, RestoreTokenStore};
pub use wayland_encoded::{
    build_direct_gst_pipeline_desc, build_direct_gst_pipeline_desc_for_codec,
    classify_unexpected_bridge_eof, encode_qmeh_frame, parse_encoded_bridge_control_line,
    read_next_qmeh_frame, BitrateTrigger, DirectEncoderKind, DirectEncoderPreference,
    DirectVideoCodec, EncodedAudioPacket, EncodedCaptureFrame, EncodedFrameSource, ResizeTrigger,
    WaylandEncodedConfig, WaylandEncodedH264Source, WaylandEncodedReady,
    DIRECT_H264_MAX_HARDWARE_DIMENSION, ENCODED_FRAME_FLAG_HEVC, ENCODED_FRAME_FLAG_KEYFRAME,
    ENCODED_FRAME_HEADER_BYTES, ENCODED_FRAME_MAGIC, MAX_ENCODED_FRAME_BYTES,
    WAYLAND_ENCODED_BRIDGE_SCRIPT,
};
pub use wayland_live::{
    build_wayland_gstreamer_caps, default_restore_token_dir, has_persisted_restore_token,
    mutter_cursor_mode, parse_wayland_bridge_control_line, WaylandBackendPreference,
    WaylandBridgeReady, WaylandPortalCaptureConfig, WaylandPortalFrameSource,
    DEFAULT_PORTAL_PROFILE, TOKEN_DIR_ENV,
};
