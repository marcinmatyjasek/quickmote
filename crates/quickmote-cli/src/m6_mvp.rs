//! Milestone M6 (Complete MVP) CLI subcommand handlers and live `verify-mvp` runner.
//!
//! Provides the full MVP command-line management surface (`devices`, `pair`, `connect`,
//! `status`, `disconnect`, `diagnostics`, `wake`) and the live end-to-end `verify-mvp`
//! verification suite exercising mutual-TLS identity/pairing/trust/permissions/revocation,
//! auto-reconnection & host pre-session state restoration, bidirectional QUIC clipboard
//! synchronization, bidirectional input/localization readiness, and MVP performance/resource
//! target evaluation with honest `UNVERIFIED` reporting.

use std::fmt::Write as _;
use std::fs;
use std::io::{Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use quickmote_capture::{
    CapturePixelFormat, FrameSource, SyntheticFrameSource, SyntheticSourceConfig,
};
use quickmote_core::{
    default_config_dir, derive_confirmation_code, evaluate_performance_targets,
    evaluate_resource_targets, format_qr_payload, load_existing_identity, load_or_create_identity,
    measure_current_process_rss_mb, measure_file_size_mb, parse_qr_payload,
    parse_tailscale_status_json, ClipboardSyncEngine, DeviceCatalog, DeviceFingerprint,
    DevicePermissions, DisplayLayoutSnapshot, DisplayMode, FakeClipboardBackend,
    FakeHostStateBackend, FileTrustStore, HostLifecycleManager, HostRestoreSettings,
    MvpPerformanceTargets, MvpResourceTargets, ObservedPerformance, ObservedResources,
    PairedDevice, PairingChallenge, PairingCode, PairingManager, PreSessionState,
    ReconnectController, ReconnectDecision, ReconnectPolicy, RestoreTrigger, StorageMode,
    TailscalePeer, TargetCheckStatus, TargetEvaluation, TrustStore, DEFAULT_PAIRING_TTL_SECS,
    DEFAULT_RESTORE_GRACE_WINDOW,
};
use quickmote_input::{
    evdev, mac, InputTranslator, KeyMappingMode, LinuxKeyInput, LinuxKeyMappingMode,
    LinuxToMacInputTranslator, MacKeyInput,
};
use quickmote_media::{
    probe_ffmpeg_encoders, probe_ffmpeg_hwaccels, Codec, DecodedFrame, DecoderBackendKind,
    EncoderBackendKind, EncoderConfig, FrameTimestamps, PixelFormat, RawFrame, VideoDimensions,
};
use quickmote_probe::sanitize::{json_quote, parse_json, sanitize_text, JsonValue};
use quickmote_protocol::{
    ClipboardMessage, FeatureFlags, FrameReassemblerConfig, InputEventPayload, KeyState,
    ModifierFlags, NegotiationOffer, ProtocolVersion,
};
use quickmote_transport::{
    pair_over_quic, CertificateFingerprint, ClientAuthPolicy, ClientConnectConfig, ClientRecvEvent,
    ClientVideoSession, EphemeralIdentity, HostStreamConfig, NetworkPolicy, QuicPairApproval,
    QuicVideoServer, TransportError, TransportTimeouts, TrustPolicy, VideoStreamParams,
};
use tokio::sync::watch;

use crate::cli::{
    ClickLatencyBenchConfig, ClientCliConfig, ConnectCliConfig, DecoderChoice, DevicesAction,
    DevicesCliConfig, DiagnosticsCliConfig, DisconnectCliConfig, EncoderChoice, OutputFormat,
    PairAction, PairCliConfig, StatusCliConfig, VerifyMvpConfig, WakeCliConfig,
};
use crate::error::M2Error;
use crate::runner::{
    build_decoder_with_format_and_codec, build_encoder, current_platform_id,
    host_keyframe_interval, negotiation_offer, negotiation_offer_for_codec,
    preferred_wayland_capture_format, run_click_latency_bench, run_clipboard_sync_loop,
    run_connected_client_session, BuiltEncoder, M2SessionReport, SCHEMA_VERSION,
};
use crate::sink::resolve_linux_viewer_script;

const TRUST_STORE_FILE: &str = "trust-store.json";
const PENDING_PAIRINGS_FILE: &str = "pending-pairings.json";
const SESSIONS_FILE: &str = "sessions.json";
const DEFAULT_QUICKMOTE_PORT: u16 = 4433;
const MACOS_TAILSCALE_APP_CLI: &str = "/Applications/Tailscale.app/Contents/MacOS/Tailscale";

/// Active local session entry recorded in `sessions.json` for `status` and `disconnect`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveSessionRecord {
    /// Unique local registry record identifier (serialized as JSON `session_id`).
    pub record_id: String,
    /// User-supplied target name, device ID, or address.
    pub target: String,
    /// Paired device identifier when connected to a known paired device.
    pub device_id: Option<String>,
    /// Resolved remote socket address string (`ip:port`).
    pub address: String,
    /// Unix epoch timestamp (seconds) when the session was opened.
    pub started_at_secs: u64,
    /// Local client process ID owning this session.
    pub pid: u32,
}

/// File-backed registry of active local Quickmote client sessions (`0600` JSON).
#[derive(Debug, Clone)]
pub struct ActiveSessionRegistry {
    path: PathBuf,
    sessions: Vec<ActiveSessionRecord>,
}

impl ActiveSessionRegistry {
    /// Opens an existing `sessions.json` registry or initializes an empty one if absent.
    ///
    /// # Errors
    ///
    /// Returns [`M2Error::Io`] or [`M2Error::Cli`] if an existing registry file cannot be read or parsed.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, M2Error> {
        let path = path.into();
        let mut sessions = Vec::new();
        if path.exists() {
            let raw = fs::read_to_string(&path)?;
            sessions = parse_sessions_json(&raw)?;
        }
        Ok(Self { path, sessions })
    }

    /// Returns all currently recorded active sessions.
    #[must_use]
    pub fn list(&self) -> &[ActiveSessionRecord] {
        &self.sessions
    }

    /// Registers a new active session and persists the registry with `0600` permissions.
    ///
    /// # Errors
    ///
    /// Returns [`M2Error`] if atomic file persistence fails.
    pub fn register(&mut self, record: ActiveSessionRecord) -> Result<(), M2Error> {
        self.sessions.retain(|s| s.record_id != record.record_id);
        self.sessions.push(record);
        self.persist()
    }

    /// Removes entries whose owning PID is no longer alive according to `is_alive`.
    ///
    /// # Errors
    ///
    /// Returns [`M2Error`] if persisting the pruned registry fails.
    pub fn prune_stale_with<F>(&mut self, mut is_alive: F) -> Result<usize, M2Error>
    where
        F: FnMut(u32) -> bool,
    {
        let before = self.sessions.len();
        self.sessions.retain(|s| is_alive(s.pid));
        let pruned = before.saturating_sub(self.sessions.len());
        if pruned > 0 {
            self.persist()?;
        }
        Ok(pruned)
    }

    /// Removes a specific active session by its local registry `record_id` if present.
    ///
    /// # Errors
    ///
    /// Returns [`M2Error`] if persisting the updated registry fails.
    pub fn remove_by_id(&mut self, record_id: &str) -> Result<bool, M2Error> {
        let before = self.sessions.len();
        self.sessions.retain(|s| s.record_id != record_id);
        let removed = self.sessions.len() != before;
        if removed {
            self.persist()?;
        }
        Ok(removed)
    }

    /// Disconnects and removes a matching active session.
    ///
    /// When `target` is `None`:
    /// - If 0 sessions are active, returns an error.
    /// - If 1 session is active, removes and returns it.
    /// - If >1 sessions are active, returns an explicit error requiring a target.
    ///
    /// # Errors
    ///
    /// Returns [`M2Error::Cli`] if no session matches, multiple sessions require an explicit
    /// target, or persistence fails.
    pub fn disconnect(&mut self, target: Option<&str>) -> Result<ActiveSessionRecord, M2Error> {
        if self.sessions.is_empty() {
            return Err(M2Error::Cli("no active sessions to disconnect".to_string()));
        }

        let index = match target {
            None => {
                if self.sessions.len() > 1 {
                    return Err(M2Error::Cli(format!(
                        "multiple active sessions ({}); specify a target (`disconnect <target>`) to select which session to end",
                        self.sessions.len()
                    )));
                }
                0
            }
            Some(needle) => {
                let needle_lower = needle.trim().to_ascii_lowercase();
                let matches: Vec<usize> = self
                    .sessions
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| {
                        s.record_id.eq_ignore_ascii_case(&needle_lower)
                            || s.target.eq_ignore_ascii_case(&needle_lower)
                            || s.address.eq_ignore_ascii_case(&needle_lower)
                            || s.device_id
                                .as_deref()
                                .is_some_and(|id| id.eq_ignore_ascii_case(&needle_lower))
                    })
                    .map(|(i, _)| i)
                    .collect();
                match matches.as_slice() {
                    [] => {
                        return Err(M2Error::Cli(format!(
                            "no active session matches target `{needle}`"
                        )));
                    }
                    [only] => *only,
                    _ => {
                        return Err(M2Error::Cli(format!(
                            "multiple active sessions match `{needle}`; specify the exact session_id"
                        )));
                    }
                }
            }
        };

        let removed = self.sessions.remove(index);
        self.persist()?;
        Ok(removed)
    }

    fn persist(&self) -> Result<(), M2Error> {
        let json = serialize_sessions_json(&self.sessions);
        write_secure_file(&self.path, json.as_bytes())
    }
}

/// Sanitized aggregate Tailscale reachability snapshot containing zero IPs or tailnet hostnames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailscaleReachability {
    /// Whether the local `tailscale status --json` command succeeded.
    pub available: bool,
    /// Sanitized status label (`"available"` or `"unavailable"`).
    pub status: String,
    /// Total non-self Tailscale peers reported.
    pub peer_count: usize,
    /// Number of peers currently reported online.
    pub online_peers: usize,
    /// Number of peers with a direct path.
    pub direct_peers: usize,
    /// Number of peers currently using a DERP relay.
    pub relayed_peers: usize,
}

/// Resolved target parameters produced for `quickmote-cli connect <target>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedConnectTarget {
    /// Remote host socket address.
    pub socket_addr: SocketAddr,
    /// Optional pinned server certificate fingerprint loaded from the trust store.
    pub pinned_fingerprint: Option<CertificateFingerprint>,
    /// Optional paired device identifier when resolved from the trust store.
    pub device_id: Option<String>,
    /// Display label for the target device.
    pub display_name: String,
}

/// Verification summary for Milestone M6 pairing, mutual-TLS trust, permissions, revocation, and
/// portable non-persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct M6TrustAndPairingChecks {
    /// Persistent host and client identities preserve identical SHA-256 fingerprints across reload.
    pub identity_fingerprint_stable_across_reload: bool,
    /// Portable ephemeral mode generates identities without writing any files to disk.
    pub portable_writes_zero_files: bool,
    /// Single-use 5-minute pairing code redeems once, rejects replay, and round-trips QR URI.
    pub pairing_code_single_use_and_qr_verified: bool,
    /// Confirmation code derivation is symmetric across client and host fingerprints.
    pub symmetric_confirmation_code_verified: bool,
    /// Authorized full-permission mutual-TLS client negotiates input + clipboard and matching peer fingerprint.
    pub full_permission_mtls_session_verified: bool,
    /// Restricting a paired client to `view_only` strips both `INPUT_CONTROL` and `CLIPBOARD_TEXT` live.
    pub view_only_strips_input_and_clipboard: bool,
    /// Revoking a paired client causes immediate `TransportError::AccessDenied` rejection on reconnect.
    pub revoked_client_rejected_access_denied: bool,
    /// Unpaired client identity is rejected with `TransportError::AccessDenied`.
    pub unpaired_client_rejected_access_denied: bool,
}

impl M6TrustAndPairingChecks {
    /// Returns `true` when every M6 trust, pairing, permission, revocation, and portable check passed.
    #[must_use]
    pub const fn all_passed(&self) -> bool {
        self.identity_fingerprint_stable_across_reload
            && self.portable_writes_zero_files
            && self.pairing_code_single_use_and_qr_verified
            && self.symmetric_confirmation_code_verified
            && self.full_permission_mtls_session_verified
            && self.view_only_strips_input_and_clipboard
            && self.revoked_client_rejected_access_denied
            && self.unpaired_client_rejected_access_denied
    }
}

/// Verification summary for client auto-reconnection and host pre-session state restoration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct M6ReconnectAndRestoreChecks {
    /// Reconnecting within the 120s grace window resumes without restoring layout or relocking screen.
    pub reconnect_within_grace_preserves_state: bool,
    /// Live `SessionCancel` over QUIC control stream immediately restores layout and relocks screen.
    pub session_cancel_restores_layout_and_relocks: bool,
    /// Session end preserves open desktop applications and keeps the local user signed in.
    pub preserved_apps_and_kept_signed_in: bool,
    /// 120-second disconnect timeout restores display layout and screen lock even without cancel.
    pub disconnect_timeout_restores_without_cancel: bool,
    /// Client `ReconnectController::cancel()` immediately halts reconnection retries.
    pub client_cancel_halts_retries_immediately: bool,
}

impl M6ReconnectAndRestoreChecks {
    /// Returns `true` when every M6 reconnect and host-state restoration check passed.
    #[must_use]
    pub const fn all_passed(&self) -> bool {
        self.reconnect_within_grace_preserves_state
            && self.session_cancel_restores_layout_and_relocks
            && self.preserved_apps_and_kept_signed_in
            && self.disconnect_timeout_restores_without_cancel
            && self.client_cancel_halts_retries_immediately
    }
}

/// Verification summary for bidirectional UTF-8 clipboard sync over QUIC `ClipboardChannel`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct M6ClipboardSyncChecks {
    /// Client-to-host UTF-8 clipboard update with Polish diacritics arrived intact over QUIC.
    pub client_to_host_polish_utf8_verified: bool,
    /// Host-to-client UTF-8 clipboard update with uppercase Polish diacritics arrived intact over QUIC.
    pub host_to_client_polish_utf8_verified: bool,
    /// Neither peer echoes a remotely applied clipboard update back to the sender.
    pub zero_echo_loop_verified: bool,
}

impl M6ClipboardSyncChecks {
    /// Returns `true` when every live QUIC clipboard sync and loop-prevention check passed.
    #[must_use]
    pub const fn all_passed(&self) -> bool {
        self.client_to_host_polish_utf8_verified
            && self.host_to_client_polish_utf8_verified
            && self.zero_echo_loop_verified
    }
}

/// Verification summary for bidirectional Mac <-> Ubuntu input translation and viewer localization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct M6BidirectionalReadinessChecks {
    /// Mac -> Ubuntu `Cmd+C -> Ctrl+C` and Polish `ą`/`ł` translation verified.
    pub mac_to_linux_cmd_c_and_polish_verified: bool,
    /// Ubuntu -> Mac `Ctrl+C -> Cmd+C` and Polish `ą`/`ł` translation verified.
    pub linux_to_mac_ctrl_c_and_polish_verified: bool,
    /// Native macOS SwiftUI and Linux GTK4 viewer English/Polish localization verified available.
    pub viewers_en_pl_localization_available: bool,
}

impl M6BidirectionalReadinessChecks {
    /// Returns `true` when every bidirectional input and localization check passed.
    #[must_use]
    pub const fn all_passed(&self) -> bool {
        self.mac_to_linux_cmd_c_and_polish_verified
            && self.linux_to_mac_ctrl_c_and_polish_verified
            && self.viewers_en_pl_localization_available
    }
}

/// Live performance and resource measurements evaluated against MVP targets.
#[derive(Debug, Clone, PartialEq)]
pub struct M6PerformanceAndResourcesSummary {
    /// Measured loopback stream width in pixels.
    pub width: u32,
    /// Measured loopback stream height in pixels.
    pub height: u32,
    /// Target loopback stream FPS.
    pub target_fps: u32,
    /// Active video codec identifier.
    pub codec: String,
    /// Active host encoder backend identifier.
    pub encoder_backend: String,
    /// Active client decoder backend identifier.
    pub decoder_backend: String,
    /// Whether the active encoder backend uses hardware acceleration.
    pub encoder_hardware_accelerated: bool,
    /// Whether the active decoder backend uses hardware acceleration.
    pub decoder_hardware_accelerated: bool,
    /// Measured time from QUIC connect initiation through handshake to first decoded frame (ms).
    pub time_to_usable_ms: f64,
    /// Achieved frames per second during loopback streaming.
    pub achieved_fps: f64,
    /// Observed dropped frames percentage during loopback streaming.
    pub dropped_frame_pct: f64,
    /// Median (P50) click-to-display loopback latency in milliseconds.
    pub click_p50_ms: f64,
    /// P95 click-to-display loopback latency in milliseconds.
    pub click_p95_ms: f64,
    /// P99 click-to-display loopback latency in milliseconds.
    pub click_p99_ms: f64,
    /// Number of timed-out click probes.
    pub click_timeouts: u64,
    /// Live resident set size (RSS) of the current process in MiB when available.
    pub process_rss_mb: Option<f64>,
    /// Measured size of the current `quickmote-cli` executable binary in MiB.
    pub binary_size_mb: f64,
    /// Evaluation of observed metrics against [`MvpPerformanceTargets`].
    pub performance_evaluations: Vec<TargetEvaluation>,
    /// Evaluation of observed metrics against [`MvpResourceTargets`].
    pub resource_evaluations: Vec<TargetEvaluation>,
}

/// Complete Milestone M6 (`verify-mvp`) end-to-end verification report.
#[derive(Debug, Clone, PartialEq)]
pub struct M6VerifyReport {
    /// JSON schema version (`1`).
    pub schema_version: u32,
    /// Execution mode identifier (`"verify-mvp"`).
    pub mode: String,
    /// Current host platform and CPU architecture string.
    pub platform: String,
    /// Live QUIC pairing, mutual-TLS trust, permissions, revocation, and portable checks.
    pub trust_and_pairing: M6TrustAndPairingChecks,
    /// Live QUIC auto-reconnection and host pre-session state restoration checks.
    pub reconnect_and_restore: M6ReconnectAndRestoreChecks,
    /// Live QUIC bidirectional UTF-8 clipboard sync and loop-prevention checks.
    pub clipboard_sync: M6ClipboardSyncChecks,
    /// Bidirectional Mac <-> Ubuntu input translation and viewer EN/PL readiness checks.
    pub bidirectional_readiness: M6BidirectionalReadinessChecks,
    /// Live performance/resource measurements and MVP target evaluations.
    pub performance_and_resources: M6PerformanceAndResourcesSummary,
    /// Items that remain `UNVERIFIED` in this local environment.
    pub unverified_items: Vec<String>,
    /// Non-fatal warnings recorded during execution.
    pub warnings: Vec<String>,
}

/// Executes the `devices` MVP subcommand using live Tailscale peer discovery when listing.
///
/// # Errors
///
/// Returns [`M2Error`] if configuration directory resolution or trust-store I/O fails.
pub fn run_devices_cli(config: &DevicesCliConfig) -> Result<String, M2Error> {
    let discovered = match &config.action {
        DevicesAction::List { .. } => probe_tailscale_peers().unwrap_or_default(),
        _ => Vec::new(),
    };
    run_devices_cli_with_peers(config, &discovered)
}

/// Executes the `devices` MVP subcommand against a caller-supplied list of discovered
/// [`TailscalePeer`] records (enabling deterministic offline testing).
///
/// # Errors
///
/// Returns [`M2Error`] if trust-store operations or persistence fail.
pub fn run_devices_cli_with_peers(
    config: &DevicesCliConfig,
    discovered: &[TailscalePeer],
) -> Result<String, M2Error> {
    let dir = resolve_effective_config_dir(config.config_dir.as_deref())?;
    let mut store = FileTrustStore::open(dir.join(TRUST_STORE_FILE))?;

    match &config.action {
        DevicesAction::List {
            search,
            favorites_only,
        } => {
            let paired: Vec<PairedDevice> = store.list_all().into_iter().cloned().collect();
            let catalog = DeviceCatalog::build(&paired, discovered);
            let mut entries = if let Some(query) = search.as_deref() {
                catalog.search(query)
            } else {
                catalog.entries().iter().collect()
            };
            if *favorites_only {
                entries.retain(|entry| entry.favorite);
            }

            match config.output_format {
                OutputFormat::Json => {
                    let mut out = String::new();
                    out.push_str("{\n");
                    let _ = writeln!(out, "  \"schema_version\": {SCHEMA_VERSION},");
                    out.push_str("  \"command\": \"devices\",\n");
                    out.push_str("  \"action\": \"list\",\n");
                    let _ = writeln!(out, "  \"count\": {},", entries.len());
                    out.push_str("  \"devices\": [");
                    if !entries.is_empty() {
                        out.push('\n');
                        for (idx, entry) in entries.iter().enumerate() {
                            out.push_str("    {\n");
                            let _ = writeln!(
                                out,
                                "      \"device_id\": {},",
                                json_quote(&entry.device_id)
                            );
                            let _ = writeln!(out, "      \"name\": {},", json_quote(&entry.name));
                            match entry.address.as_deref() {
                                Some(addr) => {
                                    let _ = writeln!(
                                        out,
                                        "      \"address\": {},",
                                        json_quote_raw(addr)
                                    );
                                }
                                None => out.push_str("      \"address\": null,\n"),
                            }
                            let _ = writeln!(out, "      \"paired\": {},", entry.paired);
                            let _ = writeln!(out, "      \"favorite\": {},", entry.favorite);
                            let _ = writeln!(out, "      \"online\": {},", entry.online);
                            let _ = writeln!(
                                out,
                                "      \"connection_type\": {},",
                                json_quote(&entry.connection_type)
                            );
                            match entry.permissions {
                                Some(perms) => {
                                    let _ = writeln!(
                                        out,
                                        "      \"permissions\": {},",
                                        json_quote(&perms.to_string())
                                    );
                                }
                                None => out.push_str("      \"permissions\": null,\n"),
                            }
                            let _ = writeln!(out, "      \"can_connect\": {},", entry.can_connect);
                            let _ = writeln!(out, "      \"can_wake\": {}", entry.can_wake);
                            out.push_str("    }");
                            if idx + 1 < entries.len() {
                                out.push(',');
                            }
                            out.push('\n');
                        }
                        out.push_str("  ]\n");
                    } else {
                        out.push_str("]\n");
                    }
                    out.push_str("}\n");
                    Ok(out)
                }
                OutputFormat::Text => {
                    let mut out = String::new();
                    let _ = writeln!(out, "Quickmote Devices ({})", entries.len());
                    if entries.is_empty() {
                        let _ = writeln!(out, "  (no matching devices)");
                    } else {
                        for entry in entries {
                            let fav_mark = if entry.favorite { "*" } else { " " };
                            let status = if entry.online { "online" } else { "offline" };
                            let perms = entry
                                .permissions
                                .map_or_else(|| "-".to_string(), |p| p.to_string());
                            let _ = writeln!(
                                out,
                                "  {fav_mark} {} ({}) | paired={} | {} | {} | perms={}",
                                sanitize_text(&entry.name),
                                sanitize_text(&entry.device_id),
                                entry.paired,
                                status,
                                sanitize_text(&entry.connection_type),
                                perms
                            );
                        }
                    }
                    Ok(out)
                }
            }
        }
        DevicesAction::Add {
            name,
            addr,
            fingerprint,
            permissions,
            favorite,
        } => {
            let device_id = derive_device_id_from_fp(fingerprint);
            let device = PairedDevice {
                device_id,
                name: name.clone(),
                fingerprint: *fingerprint,
                address: Some(addr.clone()),
                favorite: *favorite,
                permissions: *permissions,
                paired_at_secs: unix_now_secs(),
                last_seen_secs: None,
                revoked: false,
            };
            store.upsert_device(device.clone())?;
            Ok(render_device_mutation("add", &device, config.output_format))
        }
        DevicesAction::SetPermissions {
            device_id,
            permissions,
        } => {
            let updated = store.set_permissions(device_id, *permissions)?;
            Ok(render_device_mutation(
                "set-permissions",
                &updated,
                config.output_format,
            ))
        }
        DevicesAction::SetFavorite {
            device_id,
            favorite,
        } => {
            let updated = store.set_favorite(device_id, *favorite)?;
            Ok(render_device_mutation(
                "favorite-set",
                &updated,
                config.output_format,
            ))
        }
        DevicesAction::Revoke { device_id } => {
            let updated = store.revoke(device_id)?;
            let policy_path = dir.join(crate::apps_cli::ACCESS_POLICY_FILE);
            if policy_path.exists() {
                if let Ok(mut policy_store) =
                    quickmote_core::FileAccessPolicyStore::open(&policy_path)
                {
                    if policy_store.get_policy(device_id).is_some() {
                        let _ = policy_store.revoke_device(device_id);
                    }
                }
            }
            let _ = crate::apps_cli::bump_policy_generation(
                &dir,
                quickmote_apps::admin_sync::RevocationAction::Unpair,
                &quickmote_apps::admin_sync::RevocationScope::SingleDevice {
                    device_id: device_id.clone(),
                },
            );
            Ok(render_device_mutation(
                "revoke",
                &updated,
                config.output_format,
            ))
        }
    }
}

/// Executes the `pair` MVP subcommand (generate or redeem a single-use pairing code).
///
/// # Errors
///
/// Returns [`M2Error`] if identity generation, code redemption, or secure file storage fails.
pub fn run_pair_cli(config: &PairCliConfig) -> Result<String, M2Error> {
    let now_secs = unix_now_secs();
    match &config.action {
        PairAction::Approve => {
            let code = read_pairing_code()?;
            let dir = resolve_effective_config_dir(config.config_dir.as_deref())?;
            let mut store = PendingPairingStore::open(dir.join(PENDING_PAIRINGS_FILE))?;
            store.approve(code)?;
            Ok(r#"{"approved":true}"#.to_string())
        }
        PairAction::Generate {
            require_approval,
            name,
            addr,
            ttl_secs,
        } => {
            let storage_mode = if config.portable {
                StorageMode::PortableEphemeral
            } else {
                let dir = resolve_effective_config_dir(config.config_dir.as_deref())?;
                StorageMode::Persistent { dir }
            };
            let identity = load_or_create_identity(&storage_mode, name)?;
            let mut manager = PairingManager::new();
            let mut challenge = manager.issue_code(
                identity.device_id.clone(),
                name.clone(),
                identity.fingerprint,
                addr.clone(),
                now_secs,
                *ttl_secs,
            )?;
            let qr_uri = format_qr_payload(&challenge);

            if !config.portable {
                let dir = resolve_effective_config_dir(config.config_dir.as_deref())?;
                let mut store = PendingPairingStore::open(dir.join(PENDING_PAIRINGS_FILE))?;
                // Older hosts only understand consumed. Keep drafts closed on downgrade.
                challenge.approval_required = *require_approval;
                challenge.consumed = *require_approval;
                store.insert(challenge.clone())?;
            }

            match config.output_format {
                OutputFormat::Json => {
                    let mut out = String::new();
                    out.push_str("{\n");
                    let _ = writeln!(out, "  \"schema_version\": {SCHEMA_VERSION},");
                    out.push_str("  \"command\": \"pair\",\n");
                    out.push_str("  \"action\": \"generate\",\n");
                    let _ = writeln!(out, "  \"portable\": {},", config.portable);
                    let _ = writeln!(
                        out,
                        "  \"host_device_id\": {},",
                        json_quote_raw(&challenge.host_device_id)
                    );
                    let _ = writeln!(
                        out,
                        "  \"host_name\": {},",
                        json_quote_raw(&challenge.host_name)
                    );
                    let _ = writeln!(
                        out,
                        "  \"host_fingerprint\": {},",
                        json_quote_raw(&challenge.host_fingerprint.to_hex_colon())
                    );
                    let _ = writeln!(
                        out,
                        "  \"code\": {},",
                        json_quote_raw(challenge.code.as_str())
                    );
                    let _ = writeln!(out, "  \"qr_uri\": {},", json_quote_raw(&qr_uri));
                    let _ = writeln!(out, "  \"ttl_secs\": {},", ttl_secs);
                    let _ = writeln!(out, "  \"expires_at_secs\": {}", challenge.expires_at_secs);
                    out.push_str("}\n");
                    Ok(out)
                }
                OutputFormat::Text => {
                    let mut out = String::new();
                    let _ = writeln!(out, "Quickmote Single-Use Pairing Code");
                    let _ = writeln!(out, "  Code        : {}", challenge.code);
                    let _ = writeln!(out, "  Expires In  : {} s", ttl_secs);
                    let _ = writeln!(out, "  Host ID     : {}", challenge.host_device_id);
                    let _ = writeln!(
                        out,
                        "  Fingerprint : {}",
                        challenge.host_fingerprint.to_hex_colon()
                    );
                    let _ = writeln!(out, "  QR URI      : {qr_uri}");
                    let _ = writeln!(
                        out,
                        "  Storage     : {}",
                        if config.portable {
                            "portable (ephemeral, zero files written)"
                        } else {
                            "persistent (0600 pending challenge stored)"
                        }
                    );
                    Ok(out)
                }
            }
        }
        PairAction::Accept {
            code,
            peer_name,
            peer_fingerprint,
            permissions,
        } => {
            if config.portable {
                return Err(M2Error::Cli(
                    "`pair --accept-code` cannot persist trusted peers in `--portable` mode"
                        .to_string(),
                ));
            }
            let dir = resolve_effective_config_dir(config.config_dir.as_deref())?;
            let mut pending = PendingPairingStore::open(dir.join(PENDING_PAIRINGS_FILE))?;
            let challenge = pending.redeem(code, now_secs)?;

            let confirmation_code =
                derive_confirmation_code(peer_fingerprint, &challenge.host_fingerprint);
            let peer_device_id = derive_device_id_from_fp(peer_fingerprint);
            let paired_device = PairedDevice {
                device_id: peer_device_id.clone(),
                name: peer_name.clone(),
                fingerprint: *peer_fingerprint,
                address: None,
                favorite: false,
                permissions: *permissions,
                paired_at_secs: now_secs,
                last_seen_secs: Some(now_secs),
                revoked: false,
            };

            let mut trust = FileTrustStore::open(dir.join(TRUST_STORE_FILE))?;
            trust.upsert_device(paired_device.clone())?;

            match config.output_format {
                OutputFormat::Json => {
                    let mut out = String::new();
                    out.push_str("{\n");
                    let _ = writeln!(out, "  \"schema_version\": {SCHEMA_VERSION},");
                    out.push_str("  \"command\": \"pair\",\n");
                    out.push_str("  \"action\": \"accept\",\n");
                    out.push_str("  \"paired\": true,\n");
                    let _ = writeln!(
                        out,
                        "  \"confirmation_code\": {},",
                        json_quote(&confirmation_code)
                    );
                    let _ = writeln!(
                        out,
                        "  \"peer_device_id\": {},",
                        json_quote(&paired_device.device_id)
                    );
                    let _ = writeln!(out, "  \"peer_name\": {},", json_quote(&paired_device.name));
                    let _ = writeln!(
                        out,
                        "  \"peer_fingerprint\": {},",
                        json_quote(&paired_device.fingerprint.to_hex_colon())
                    );
                    let _ = writeln!(
                        out,
                        "  \"permissions\": {}",
                        json_quote(&paired_device.permissions.to_string())
                    );
                    out.push_str("}\n");
                    Ok(out)
                }
                OutputFormat::Text => {
                    let mut out = String::new();
                    let _ = writeln!(out, "Quickmote Pairing Accepted");
                    let _ = writeln!(
                        out,
                        "  Peer        : {}",
                        sanitize_text(&paired_device.name)
                    );
                    let _ = writeln!(
                        out,
                        "  Peer ID     : {}",
                        sanitize_text(&paired_device.device_id)
                    );
                    let _ = writeln!(out, "  Confirm Code: {confirmation_code}");
                    let _ = writeln!(out, "  Permissions : {}", paired_device.permissions);
                    Ok(out)
                }
            }
        }
        PairAction::Remote { .. } => Err(M2Error::Cli(
            "`pair --remote` requires the async entrypoint (`run_pair_cli_async`)".to_string(),
        )),
    }
}

/// Async entrypoint for the `pair` MVP subcommand, supporting local code generation, manual code
/// acceptance, and one-step mutual-TLS pairing with a remote host over QUIC (`--remote`).
///
/// # Errors
///
/// Returns [`M2Error`] if pairing handshake, code validation, or trust-store persistence fails.
pub async fn run_pair_cli_async(config: &PairCliConfig) -> Result<String, M2Error> {
    let PairAction::Remote {
        remote_addr,
        code,
        client_name,
        host_name_override,
        expected_fingerprint,
        favorite,
        allow_loopback,
    } = &config.action
    else {
        return run_pair_cli(config);
    };

    let now_secs = unix_now_secs();
    let dir = if config.portable {
        None
    } else {
        Some(resolve_effective_config_dir(config.config_dir.as_deref())?)
    };
    let storage_mode = match &dir {
        Some(path) => StorageMode::Persistent { dir: path.clone() },
        None => StorageMode::PortableEphemeral,
    };
    let identity = load_or_create_identity(&storage_mode, client_name)?;
    let client_tls =
        EphemeralIdentity::from_der(identity.cert_der.clone(), identity.key_der.clone())?;

    let network_policy = if *allow_loopback {
        NetworkPolicy::TailscaleOrLoopback
    } else {
        NetworkPolicy::TailscaleOnly
    };
    let trust_policy = match *expected_fingerprint {
        Some(fp) => TrustPolicy::PinnedFingerprint(fp),
        None => TrustPolicy::PrototypeTrustOnFirstUse,
    };
    let paired = pair_over_quic(
        *remote_addr,
        network_policy,
        trust_policy,
        TransportTimeouts::default(),
        &client_tls,
        code,
        client_name,
    )
    .await?;

    let host_fp = DeviceFingerprint::parse_hex(&paired.host_fingerprint.to_hex_colon())?;
    let granted_perms = DevicePermissions::from_bits(paired.permissions_bits);
    let display_name = host_name_override
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| paired.host_name.clone());
    let host_device_id = if paired.host_device_id.trim().is_empty() {
        derive_device_id_from_fp(&host_fp)
    } else {
        paired.host_device_id.clone()
    };

    if let Some(ref cfg_dir) = dir {
        let mut trust = FileTrustStore::open(cfg_dir.join(TRUST_STORE_FILE))?;
        trust.upsert_device(PairedDevice {
            device_id: host_device_id.clone(),
            name: display_name.clone(),
            fingerprint: host_fp,
            address: Some(remote_addr.to_string()),
            favorite: *favorite,
            permissions: if granted_perms.contains(DevicePermissions::VIEW) {
                granted_perms
            } else {
                DevicePermissions::mvp_default()
            },
            paired_at_secs: now_secs,
            last_seen_secs: Some(now_secs),
            revoked: false,
        })?;
    }

    match config.output_format {
        OutputFormat::Json => {
            let mut out = String::new();
            out.push_str("{\n");
            let _ = writeln!(out, "  \"schema_version\": {SCHEMA_VERSION},");
            out.push_str("  \"command\": \"pair\",\n");
            out.push_str("  \"action\": \"remote\",\n");
            out.push_str("  \"paired\": true,\n");
            let _ = writeln!(
                out,
                "  \"host_device_id\": {},",
                json_quote_raw(&host_device_id)
            );
            let _ = writeln!(out, "  \"host_name\": {},", json_quote_raw(&display_name));
            let _ = writeln!(
                out,
                "  \"host_fingerprint\": {},",
                json_quote_raw(&host_fp.to_hex_colon())
            );
            let _ = writeln!(
                out,
                "  \"address\": {},",
                json_quote_raw(&remote_addr.to_string())
            );
            let _ = writeln!(
                out,
                "  \"permissions\": {}",
                json_quote_raw(&granted_perms.to_string())
            );
            out.push_str("}\n");
            Ok(out)
        }
        OutputFormat::Text => {
            let mut out = String::new();
            let _ = writeln!(out, "Paired with Quickmote Host");
            let _ = writeln!(out, "  Host        : {display_name}");
            let _ = writeln!(out, "  Host ID     : {host_device_id}");
            let _ = writeln!(out, "  Address     : {remote_addr}");
            let _ = writeln!(out, "  Fingerprint : {}", host_fp.to_hex_colon());
            let _ = writeln!(out, "  Permissions : {granted_perms}");
            Ok(out)
        }
    }
}

/// Redeems a pending single-use host pairing code on behalf of an incoming mutual-TLS client and
/// persists the client in the host's [`FileTrustStore`].
pub(crate) fn redeem_pending_pairing_and_trust_client(
    config_dir: &Path,
    code: &str,
    client_name: &str,
    client_fp: &DeviceFingerprint,
    peer_ip: Option<IpAddr>,
) -> Result<QuicPairApproval, String> {
    let now_secs = unix_now_secs();
    let mut pending = PendingPairingStore::open(config_dir.join(PENDING_PAIRINGS_FILE))
        .map_err(|err| format!("failed to open pending pairings store: {err}"))?;
    let challenge = pending
        .redeem(code, now_secs)
        .map_err(|err| err.to_string())?;

    let peer_device_id = derive_device_id_from_fp(client_fp);
    let clean_client_name = if client_name.trim().is_empty() {
        peer_device_id.clone()
    } else {
        client_name.trim().to_string()
    };
    let perms = DevicePermissions::mvp_default();
    let mut trust = FileTrustStore::open(config_dir.join(TRUST_STORE_FILE))
        .map_err(|err| format!("failed to open host trust store: {err}"))?;
    let existing_addr = trust
        .get_by_id(&peer_device_id)
        .and_then(|existing| existing.address.clone());
    let address = peer_ip
        .map(|ip| SocketAddr::new(ip, DEFAULT_QUICKMOTE_PORT).to_string())
        .or(existing_addr);
    trust
        .upsert_device(PairedDevice {
            device_id: peer_device_id,
            name: clean_client_name,
            fingerprint: *client_fp,
            address,
            favorite: false,
            permissions: perms,
            paired_at_secs: now_secs,
            last_seen_secs: Some(now_secs),
            revoked: false,
        })
        .map_err(|err| format!("failed to store paired client: {err}"))?;

    Ok(QuicPairApproval {
        host_device_id: challenge.host_device_id,
        host_name: challenge.host_name,
        permissions_bits: perms.bits(),
    })
}

/// Resolves a `connect <target>` argument against the local trust store (by device ID or name) or
/// as a direct `ip:port` socket address.
///
/// # Errors
///
/// Returns [`M2Error`] if the target is a revoked device, lacks `VIEW` permission, has no stored
/// address, or is neither a paired device nor a valid `ip:port`.
pub fn resolve_connect_target(config: &ConnectCliConfig) -> Result<ResolvedConnectTarget, M2Error> {
    resolve_connect_target_inner(
        &config.target,
        config.config_dir.as_deref(),
        config.fingerprint,
        true,
    )
}

/// Resolves a Seamless Apps `<target>` argument against the local trust store (by device ID or
/// name) or as a direct `ip:port` socket address, enforcing revocation and TLS fingerprint pinning
/// without requiring the legacy Desktop `VIEW` bit (since Apps access is authorized by the host's
/// v2 access policy).
pub(crate) fn resolve_apps_connect_target(
    target: &str,
    config_dir: &Path,
) -> Result<ResolvedConnectTarget, M2Error> {
    resolve_connect_target_inner(target, Some(config_dir), None, false)
}

fn resolve_connect_target_inner(
    target: &str,
    config_dir: Option<&Path>,
    explicit_fingerprint: Option<CertificateFingerprint>,
    require_legacy_view: bool,
) -> Result<ResolvedConnectTarget, M2Error> {
    if let Ok(socket_addr) = target.parse::<SocketAddr>() {
        // Check trust store even for direct ip:port so revoked hosts are rejected and paired
        // hosts automatically enforce their pinned TLS fingerprint (no silent TOFU bypass).
        if let Ok(dir) = resolve_effective_config_dir(config_dir) {
            let trust_path = dir.join(TRUST_STORE_FILE);
            if trust_path.exists() {
                let store = FileTrustStore::open(trust_path)?;
                let addr_text = socket_addr.to_string();
                if let Some(device) = store.list_all().into_iter().find(|d| {
                    let stored = d.address.as_deref();
                    stored
                        .and_then(|a| parse_device_socket_addr(a).ok())
                        .is_some_and(|parsed| {
                            parsed == socket_addr
                                || (stored.is_some_and(|raw| raw.parse::<IpAddr>().is_ok())
                                    && parsed.ip() == socket_addr.ip())
                        })
                        || stored == Some(addr_text.as_str())
                }) {
                    if device.revoked {
                        return Err(M2Error::Mvp(quickmote_core::MvpError::Unauthorized(
                            format!(
                                "paired device `{}` ({}) at `{socket_addr}` has been revoked",
                                device.name, device.device_id
                            ),
                        )));
                    }
                    if require_legacy_view && !device.permissions.contains(DevicePermissions::VIEW)
                    {
                        return Err(M2Error::Mvp(quickmote_core::MvpError::Unauthorized(
                            format!("paired device `{}` lacks `view` permission", device.name),
                        )));
                    }
                    let pinned =
                        CertificateFingerprint::parse_hex(&device.fingerprint.to_hex_colon())?;
                    if let Some(explicit_fp) = explicit_fingerprint {
                        if explicit_fp != pinned {
                            return Err(M2Error::Mvp(quickmote_core::MvpError::Unauthorized(
                                format!(
                                    "explicit --fingerprint does not match paired device `{}`",
                                    device.name
                                ),
                            )));
                        }
                    }
                    return Ok(ResolvedConnectTarget {
                        socket_addr,
                        pinned_fingerprint: Some(pinned),
                        device_id: Some(device.device_id.clone()),
                        display_name: device.name.clone(),
                    });
                }
            }
        }

        let pinned_fingerprint = explicit_fingerprint.ok_or_else(|| {
            M2Error::Mvp(quickmote_core::MvpError::Unauthorized(format!(
                "unpaired target `{socket_addr}` requires pairing (`pair` / `devices --add`) or an explicit `--fingerprint <hex>`"
            )))
        })?;
        return Ok(ResolvedConnectTarget {
            socket_addr,
            pinned_fingerprint: Some(pinned_fingerprint),
            device_id: None,
            display_name: target.to_string(),
        });
    }

    let dir = resolve_effective_config_dir(config_dir)?;
    let trust_path = dir.join(TRUST_STORE_FILE);
    if !trust_path.exists() {
        return Err(M2Error::Cli(format!(
            "unknown target `{target}`: not a valid ip:port and no paired trust store exists"
        )));
    }
    let store = FileTrustStore::open(trust_path)?;
    let device = store
        .get_by_id(target)
        .or_else(|| store.get_by_name(target))
        .ok_or_else(|| {
            M2Error::Cli(format!(
                "unknown target `{target}`: not found in paired devices and not a valid ip:port"
            ))
        })?;

    if device.revoked {
        return Err(M2Error::Mvp(quickmote_core::MvpError::Unauthorized(
            format!(
                "paired device `{}` ({}) has been revoked",
                device.name, device.device_id
            ),
        )));
    }
    if require_legacy_view && !device.permissions.contains(DevicePermissions::VIEW) {
        return Err(M2Error::Mvp(quickmote_core::MvpError::Unauthorized(
            format!("paired device `{}` lacks `view` permission", device.name),
        )));
    }
    let socket_addr = if let Some(raw_addr) = device.address.as_deref() {
        parse_device_socket_addr(raw_addr)?
    } else {
        let discovered = probe_tailscale_peers().unwrap_or_default();
        resolve_paired_device_socket_addr_from_peers(device, &discovered).ok_or_else(|| {
            M2Error::Cli(format!(
                "paired device `{}` has no stored address and was not found on Tailscale; specify ip:port or update the device entry",
                device.name
            ))
        })?
    };
    let pinned_fingerprint = CertificateFingerprint::parse_hex(&device.fingerprint.to_hex_colon())?;

    Ok(ResolvedConnectTarget {
        socket_addr,
        pinned_fingerprint: Some(pinned_fingerprint),
        device_id: Some(device.device_id.clone()),
        display_name: device.name.clone(),
    })
}

/// Resolves a paired device's socket address from discovered Tailscale peers when `device.address`
/// is not persisted locally (e.g. when the peer initiated one-step pairing as a client).
#[must_use]
pub fn resolve_paired_device_socket_addr_from_peers(
    device: &PairedDevice,
    peers: &[TailscalePeer],
) -> Option<SocketAddr> {
    let target_name = device.name.trim().to_ascii_lowercase();
    if target_name.is_empty() {
        return None;
    }
    let matched = peers.iter().find(|peer| {
        let host = peer.hostname.trim().to_ascii_lowercase();
        let dns_short = peer
            .dns_name
            .trim()
            .trim_end_matches('.')
            .split('.')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        host == target_name
            || dns_short == target_name
            || peer
                .dns_name
                .trim()
                .trim_end_matches('.')
                .eq_ignore_ascii_case(&target_name)
    })?;
    let first_ip = matched.tailscale_ips.first()?;
    parse_device_socket_addr(first_ip).ok()
}

/// Executes the `connect <target>` MVP subcommand with automatic reconnection up to
/// `config.reconnect_window_secs` (immediate stop on Ctrl+C/cancel) and active session tracking.
///
/// # Errors
///
/// Returns [`M2Error`] if target resolution, authentication, reconnection timeout/cancellation, or
/// streaming fails.
pub async fn run_connect_cli(
    config: &ConnectCliConfig,
    mut shutdown: Option<watch::Receiver<bool>>,
) -> Result<M2SessionReport, M2Error> {
    let mut resolved = if config.pair_code_stdin {
        ResolvedConnectTarget {
            socket_addr: config
                .target
                .parse()
                .map_err(|_| M2Error::Cli("expected ip:port".into()))?,
            pinned_fingerprint: config.fingerprint,
            display_name: config.target.clone(),
            device_id: None,
        }
    } else {
        resolve_connect_target(config)?
    };
    let persist_files = !config.portable || config.remember_pairing;
    let storage_mode = if !persist_files {
        StorageMode::PortableEphemeral
    } else {
        let dir = resolve_effective_config_dir(config.config_dir.as_deref())?;
        if config.portable {
            StorageMode::PortableRemember { dir }
        } else {
            StorageMode::Persistent { dir }
        }
    };

    let identity = load_or_create_identity(&storage_mode, "quickmote-client")?;
    let client_tls =
        EphemeralIdentity::from_der(identity.cert_der.clone(), identity.key_der.clone())?;

    let network_policy = if config.allow_loopback {
        NetworkPolicy::TailscaleOrLoopback
    } else {
        NetworkPolicy::TailscaleOnly
    };
    let mut trust_policy = match resolved.pinned_fingerprint {
        Some(fp) => TrustPolicy::PinnedFingerprint(fp),
        None => TrustPolicy::PrototypeTrustOnFirstUse,
    };
    let timeouts = TransportTimeouts::with_idle_timeout_secs(config.idle_timeout_secs);
    if config.pair_code_stdin {
        let code = read_pairing_code()?;
        let approval = pair_over_quic(
            resolved.socket_addr,
            network_policy,
            trust_policy,
            timeouts,
            &client_tls,
            code.as_str(),
            "Quickmote guest",
        )
        .await?;
        resolved.pinned_fingerprint = Some(approval.host_fingerprint);
        resolved.display_name = approval.host_name;
        trust_policy = TrustPolicy::PinnedFingerprint(approval.host_fingerprint);
    }
    let mut offer = negotiation_offer(config.enable_input);
    offer.features = offer.features.union(FeatureFlags::CLIPBOARD_TEXT);

    let mut reconnect = ReconnectController::new(ReconnectPolicy {
        max_window: Duration::from_secs(config.reconnect_window_secs),
        ..ReconnectPolicy::default()
    });
    let record_id = next_record_id();
    let sessions_path = if persist_files {
        let dir = resolve_effective_config_dir(config.config_dir.as_deref())?;
        Some(dir.join(SESSIONS_FILE))
    } else {
        None
    };

    let mut disconnect_started: Option<Instant> = None;
    let mut registered_session = false;

    let final_result = loop {
        if shutdown.as_ref().is_some_and(|rx| *rx.borrow()) {
            reconnect.cancel();
            break Err(M2Error::Cli("connection cancelled by user".to_string()));
        }

        let connect_cfg = ClientConnectConfig {
            offer: offer.clone(),
            preferred_width: config.preferred_width,
            preferred_height: config.preferred_height,
            preferred_fps: 60,
            network_policy,
            trust_policy,
            reassembler: FrameReassemblerConfig::low_latency(),
        };

        let session = match ClientVideoSession::connect_with_identity(
            resolved.socket_addr,
            connect_cfg,
            timeouts,
            Some(&client_tls),
        )
        .await
        {
            Ok(session) => {
                reconnect.on_reconnected();
                disconnect_started = None;
                session
            }
            Err(err) => {
                if !is_retryable_connect_error(&err) {
                    break Err(M2Error::Transport(err));
                }
                let now_ms = report_retry(&mut disconnect_started, config.reconnect_window_secs);
                if matches!(reconnect.state(), quickmote_core::ReconnectState::Connected) {
                    reconnect.on_disconnect(now_ms);
                }
                match reconnect.record_attempt_failed(now_ms) {
                    ReconnectDecision::Wait { delay_ms, .. } => {
                        if wait_reconnect_delay_or_cancel(delay_ms, &mut shutdown).await {
                            reconnect.cancel();
                            break Err(M2Error::Cli("reconnection cancelled by user".to_string()));
                        }
                        continue;
                    }
                    ReconnectDecision::AttemptNow { .. } => continue,
                    ReconnectDecision::GiveUpTimeout {
                        elapsed_ms,
                        attempts,
                    } => {
                        break Err(M2Error::Cli(format!(
                            "reconnection timed out after {elapsed_ms} ms ({attempts} attempts): {err}"
                        )));
                    }
                    ReconnectDecision::StoppedCancelled => {
                        break Err(M2Error::Cli("reconnection cancelled by user".to_string()));
                    }
                }
            }
        };

        if !registered_session {
            if let Some(ref path) = sessions_path {
                let mut reg = ActiveSessionRegistry::open(path)?;
                let _ = reg.prune_stale_with(is_process_alive);
                reg.register(ActiveSessionRecord {
                    record_id: record_id.clone(),
                    target: resolved.display_name.clone(),
                    device_id: resolved.device_id.clone(),
                    address: resolved.socket_addr.to_string(),
                    started_at_secs: unix_now_secs(),
                    pid: std::process::id(),
                })?;
            }
            registered_session = true;
        }

        let (viewer_clipboard, clipboard_task) = if session.clipboard_enabled() {
            match session.open_clipboard_channel().await {
                Ok(channel) => {
                    let origin_id =
                        u64::from(std::process::id()).wrapping_mul(0x9E37_79B9) ^ 0x434C_4E54;
                    match config.render {
                        #[cfg(target_os = "linux")]
                        crate::cli::RenderSinkChoice::LinuxWindow => {
                            // A Wayland helper can take focus on every poll. Never fall
                            // back to polling if the private viewer pipe is unavailable.
                            crate::viewer_clipboard::ViewerClipboard::start(channel, origin_id)
                                .map(|(bridge, task)| (Some(bridge), Some(task)))
                                .unwrap_or_default()
                        }
                        _ => (
                            None,
                            Some(tokio::spawn(run_clipboard_sync_loop(channel, origin_id))),
                        ),
                    }
                }
                Err(_) => (None, None),
            }
        } else {
            (None, None)
        };

        let client_cli_cfg = ClientCliConfig {
            connect: resolved.socket_addr,
            allow_loopback: config.allow_loopback,
            fingerprint: resolved.pinned_fingerprint,
            decoder: config.decoder,
            render: config.render,
            viewer_bin: config.viewer_bin.clone(),
            lang: config.lang,
            max_frames: config.max_frames,
            preferred_width: config.preferred_width,
            preferred_height: config.preferred_height,
            enable_input: config.enable_input,
            input_mode: config.input_mode,
            idle_timeout_secs: config.idle_timeout_secs,
            output_format: config.output_format,
        };
        let stream_res = run_connected_client_session(
            session,
            &client_cli_cfg,
            Some(&resolved.display_name),
            "connect",
            viewer_clipboard,
            shutdown.clone(),
        )
        .await;

        if let Some(task) = clipboard_task {
            task.abort();
        }

        match stream_res {
            Ok(report) => break Ok(report),
            Err(M2Error::Transport(ref err))
                if is_retryable_connect_error(err)
                    && !shutdown.as_ref().is_some_and(|rx| *rx.borrow()) =>
            {
                let now_ms = report_retry(&mut disconnect_started, config.reconnect_window_secs);
                reconnect.on_disconnect(now_ms);
                match reconnect.poll(now_ms) {
                    ReconnectDecision::Wait { delay_ms, .. } => {
                        if wait_reconnect_delay_or_cancel(delay_ms, &mut shutdown).await {
                            reconnect.cancel();
                            break Err(M2Error::Cli("reconnection cancelled by user".to_string()));
                        }
                        continue;
                    }
                    ReconnectDecision::AttemptNow { .. } => continue,
                    ReconnectDecision::GiveUpTimeout {
                        elapsed_ms,
                        attempts,
                    } => {
                        break Err(M2Error::Cli(format!(
                            "reconnection timed out after {elapsed_ms} ms ({attempts} attempts): {err}"
                        )));
                    }
                    ReconnectDecision::StoppedCancelled => {
                        break Err(M2Error::Cli("reconnection cancelled by user".to_string()));
                    }
                }
            }
            Err(err) => break Err(err),
        }
    };

    if registered_session {
        if let Some(path) = sessions_path {
            if let Ok(mut reg) = ActiveSessionRegistry::open(path) {
                let _ = reg.remove_by_id(&record_id);
            }
        }
    }

    final_result
}

fn report_retry(start: &mut Option<Instant>, window_secs: u64) -> u64 {
    let anchor = *start.get_or_insert_with(Instant::now);
    let now_ms = u64::try_from(anchor.elapsed().as_millis()).unwrap_or(u64::MAX);
    eprintln!(
        "QUICKMOTE_CLIENT_EVENT retry remaining_secs={}",
        window_secs.saturating_sub(now_ms / 1000)
    );
    now_ms
}

async fn wait_reconnect_delay_or_cancel(
    delay_ms: u64,
    shutdown: &mut Option<watch::Receiver<bool>>,
) -> bool {
    let sleep = tokio::time::sleep(Duration::from_millis(delay_ms));
    tokio::pin!(sleep);
    if let Some(rx) = shutdown.as_mut() {
        tokio::select! {
            _ = &mut sleep => false,
            changed = rx.changed() => changed.is_err() || *rx.borrow(),
        }
    } else {
        sleep.await;
        false
    }
}

/// Executes the `status` MVP subcommand.
///
/// # Errors
///
/// Returns [`M2Error`] if identity loading or trust/session inspection fails.
pub fn run_status_cli(config: &StatusCliConfig) -> Result<String, M2Error> {
    let storage_label = if config.portable {
        "portable"
    } else {
        "persistent"
    };
    let (identity_opt, paired_active, active_sessions) = if config.portable {
        let id = load_or_create_identity(&StorageMode::PortableEphemeral, "quickmote-portable")?;
        (Some(id), 0usize, 0usize)
    } else {
        let dir = resolve_effective_config_dir(config.config_dir.as_deref())?;
        // Strictly read-only: never generate identity files or create directories on `status`.
        let id = load_existing_identity(&dir)?;
        let trust_path = dir.join(TRUST_STORE_FILE);
        let paired_active = if trust_path.exists() {
            FileTrustStore::open(trust_path)?.list_active().len()
        } else {
            0
        };
        let sessions_path = dir.join(SESSIONS_FILE);
        let active_sessions = if sessions_path.exists() {
            let mut sessions = ActiveSessionRegistry::open(sessions_path)?;
            let _ = sessions.prune_stale_with(is_process_alive);
            sessions.list().len()
        } else {
            0
        };
        (id, paired_active, active_sessions)
    };

    let tailscale = probe_tailscale_reachability();

    match config.output_format {
        OutputFormat::Json => {
            let mut out = String::new();
            out.push_str("{\n");
            let _ = writeln!(out, "  \"schema_version\": {SCHEMA_VERSION},");
            out.push_str("  \"command\": \"status\",\n");
            match identity_opt.as_ref() {
                Some(identity) => {
                    let _ = writeln!(out, "  \"device_id\": {},", json_quote(&identity.device_id));
                    let _ = writeln!(
                        out,
                        "  \"fingerprint\": {},",
                        json_quote(&identity.fingerprint.to_hex_colon())
                    );
                }
                None => {
                    out.push_str("  \"device_id\": null,\n");
                    out.push_str("  \"fingerprint\": null,\n");
                }
            }
            let _ = writeln!(out, "  \"storage_mode\": {},", json_quote(storage_label));
            let _ = writeln!(out, "  \"paired_devices_active\": {paired_active},");
            let _ = writeln!(out, "  \"active_sessions\": {active_sessions},");
            out.push_str("  \"tailscale\": {\n");
            let _ = writeln!(out, "    \"available\": {},", tailscale.available);
            let _ = writeln!(out, "    \"status\": {},", json_quote(&tailscale.status));
            let _ = writeln!(out, "    \"peer_count\": {},", tailscale.peer_count);
            let _ = writeln!(out, "    \"online_peers\": {},", tailscale.online_peers);
            let _ = writeln!(out, "    \"direct_peers\": {},", tailscale.direct_peers);
            let _ = writeln!(out, "    \"relayed_peers\": {}", tailscale.relayed_peers);
            out.push_str("  }\n");
            out.push_str("}\n");
            Ok(out)
        }
        OutputFormat::Text => {
            let mut out = String::new();
            let _ = writeln!(out, "Quickmote Status");
            match identity_opt.as_ref() {
                Some(identity) => {
                    let _ = writeln!(
                        out,
                        "  Device ID             : {}",
                        sanitize_text(&identity.device_id)
                    );
                    let _ = writeln!(
                        out,
                        "  Fingerprint           : {}",
                        identity.fingerprint.to_hex_colon()
                    );
                }
                None => {
                    let _ = writeln!(out, "  Device ID             : uninitialized");
                    let _ = writeln!(out, "  Fingerprint           : uninitialized");
                }
            }
            let _ = writeln!(out, "  Storage Mode          : {storage_label}");
            let _ = writeln!(out, "  Paired Devices Active : {paired_active}");
            let _ = writeln!(out, "  Active Sessions       : {active_sessions}");
            let _ = writeln!(
                out,
                "  Tailscale             : {} (peers={}, online={}, direct={}, relayed={})",
                tailscale.status,
                tailscale.peer_count,
                tailscale.online_peers,
                tailscale.direct_peers,
                tailscale.relayed_peers
            );
            Ok(out)
        }
    }
}

/// Executes the `disconnect [target]` MVP subcommand, pruning dead sessions, signaling the owning
/// live client process (`SIGINT`) so it sends `ControlMessage::SessionCancel`, and removing the
/// session record.
///
/// # Errors
///
/// Returns [`M2Error`] if no active sessions exist, multiple sessions are active without a target,
/// or no session matches the requested target.
pub fn run_disconnect_cli(config: &DisconnectCliConfig) -> Result<String, M2Error> {
    run_disconnect_cli_with_hooks(config, is_process_alive, signal_process_cancel)
}

/// Testable seam for [`run_disconnect_cli`] allowing deterministic liveness checks and signal
/// delivery verification without signaling real OS processes.
///
/// # Errors
///
/// Returns [`M2Error`] if no active sessions exist, multiple sessions are active without a target,
/// or no session matches the requested target.
pub fn run_disconnect_cli_with_hooks<FAlive, FSignal>(
    config: &DisconnectCliConfig,
    is_alive: FAlive,
    mut signal_pid: FSignal,
) -> Result<String, M2Error>
where
    FAlive: FnMut(u32) -> bool,
    FSignal: FnMut(u32) -> bool,
{
    let dir = resolve_effective_config_dir(config.config_dir.as_deref())?;
    let mut registry = ActiveSessionRegistry::open(dir.join(SESSIONS_FILE))?;
    let _ = registry.prune_stale_with(is_alive);
    let removed = registry.disconnect(config.target.as_deref())?;
    let signaled = if removed.pid != 0 && removed.pid != std::process::id() {
        signal_pid(removed.pid)
    } else {
        false
    };
    let remaining = registry.list().len();

    match config.output_format {
        OutputFormat::Json => {
            let mut out = String::new();
            out.push_str("{\n");
            let _ = writeln!(out, "  \"schema_version\": {SCHEMA_VERSION},");
            out.push_str("  \"command\": \"disconnect\",\n");
            out.push_str("  \"disconnected\": {\n");
            let _ = writeln!(
                out,
                "    \"session_id\": {},",
                json_quote_raw(&removed.record_id)
            );
            let _ = writeln!(out, "    \"target\": {},", json_quote_raw(&removed.target));
            match removed.device_id.as_deref() {
                Some(id) => {
                    let _ = writeln!(out, "    \"device_id\": {},", json_quote_raw(id));
                }
                None => out.push_str("    \"device_id\": null,\n"),
            }
            let _ = writeln!(
                out,
                "    \"address\": {},",
                json_quote_raw(&removed.address)
            );
            let _ = writeln!(out, "    \"signaled_pid\": {signaled}");
            out.push_str("  },\n");
            let _ = writeln!(out, "  \"remaining_sessions\": {remaining}");
            out.push_str("}\n");
            Ok(out)
        }
        OutputFormat::Text => {
            let mut out = String::new();
            let _ = writeln!(
                out,
                "Disconnected session {} (target={}, signaled={signaled}); remaining active sessions: {remaining}",
                removed.record_id, removed.target
            );
            Ok(out)
        }
    }
}

const KILL_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const TAILSCALE_CLI_PROBE_TIMEOUT: Duration = Duration::from_secs(4);

/// Runs an external command with `Stdio::null()` stdin and piped stdout/stderr, enforcing a hard
/// wall-clock timeout. Drains stdout and stderr concurrently on dedicated reader threads so pipes
/// can never fill and deadlock, and kills + reaps the child before returning [`std::io::ErrorKind::TimedOut`]
/// if `timeout` elapses.
pub(crate) fn run_command_with_timeout(
    cmd: &mut Command,
    timeout: Duration,
) -> std::io::Result<std::process::Output> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Put the child in its own process group so wrapper scripts without `exec`
        // (such as macOS `/usr/local/bin/tailscale`) cannot leave hanging grandchildren
        // holding stdout/stderr pipes open after a timeout.
        cmd.process_group(0);
    }

    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let child_pid = child.id();

    let kill_child_tree = |child: &mut std::process::Child| {
        #[cfg(unix)]
        if child_pid > 1 {
            let _ = Command::new("/bin/kill")
                .args(["-KILL", "--", &format!("-{child_pid}")])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let _ = child.kill();
        let _ = child.wait();
    };

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut reader) = stdout_pipe {
            let _ = reader.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut reader) = stderr_pipe {
            let _ = reader.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let mut poll_sleep = Duration::from_millis(2);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    kill_child_tree(&mut child);
                    let _ = stdout_thread.join();
                    let _ = stderr_thread.join();
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!("command timed out after {}ms", timeout.as_millis()),
                    ));
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(poll_sleep.min(remaining));
                poll_sleep = (poll_sleep * 2).min(Duration::from_millis(20));
            }
            Err(err) => {
                kill_child_tree(&mut child);
                let _ = stdout_thread.join();
                let _ = stderr_thread.join();
                return Err(err);
            }
        }
    };

    let stdout = stdout_thread.join().unwrap_or_default();
    let stderr = stderr_thread.join().unwrap_or_default();
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    if pid == std::process::id() {
        return true;
    }
    #[cfg(unix)]
    {
        let mut cmd = Command::new("kill");
        cmd.args(["-0", &pid.to_string()]);
        run_command_with_timeout(&mut cmd, KILL_PROBE_TIMEOUT).is_ok_and(|out| out.status.success())
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

fn signal_process_cancel(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let mut cmd = Command::new("kill");
        cmd.args(["-INT", &pid.to_string()]);
        run_command_with_timeout(&mut cmd, KILL_PROBE_TIMEOUT).is_ok_and(|out| out.status.success())
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

/// Executes the `diagnostics` MVP subcommand, emitting a sanitized local diagnostics snapshot.
///
/// # Errors
///
/// Returns [`M2Error`] if inspecting the current executable fails.
pub fn run_diagnostics_cli(config: &DiagnosticsCliConfig) -> Result<String, M2Error> {
    let platform = current_platform_id();
    let encoders = probe_encoder_capabilities();
    let decoders = probe_decoder_capabilities();
    let tailscale = probe_tailscale_reachability();
    let rss_mb = measure_current_process_rss_mb();
    let binary_size_mb = measure_current_binary_size_mb()?;

    let paired_devices_active = match resolve_effective_config_dir(config.config_dir.as_deref()) {
        Ok(dir) => {
            let trust_path = dir.join(TRUST_STORE_FILE);
            if trust_path.exists() {
                FileTrustStore::open(trust_path)
                    .map(|store| store.list_active().len())
                    .unwrap_or(0)
            } else {
                0
            }
        }
        Err(_) => 0,
    };

    match config.output_format {
        OutputFormat::Json => {
            let mut out = String::new();
            out.push_str("{\n");
            let _ = writeln!(out, "  \"schema_version\": {SCHEMA_VERSION},");
            out.push_str("  \"command\": \"diagnostics\",\n");
            let _ = writeln!(out, "  \"platform\": {},", json_quote(&platform));
            let _ = writeln!(
                out,
                "  \"encoder_capabilities\": [{}],",
                encoders
                    .iter()
                    .map(|e| json_quote(e))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            let _ = writeln!(
                out,
                "  \"decoder_capabilities\": [{}],",
                decoders
                    .iter()
                    .map(|d| json_quote(d))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            out.push_str("  \"tailscale\": {\n");
            let _ = writeln!(out, "    \"available\": {},", tailscale.available);
            let _ = writeln!(out, "    \"status\": {},", json_quote(&tailscale.status));
            let _ = writeln!(out, "    \"peer_count\": {},", tailscale.peer_count);
            let _ = writeln!(out, "    \"online_peers\": {},", tailscale.online_peers);
            let _ = writeln!(out, "    \"direct_peers\": {},", tailscale.direct_peers);
            let _ = writeln!(out, "    \"relayed_peers\": {}", tailscale.relayed_peers);
            out.push_str("  },\n");
            match rss_mb {
                Some(mb) => {
                    let _ = writeln!(out, "  \"process_rss_mb\": {},", fmt_f64(mb));
                }
                None => out.push_str("  \"process_rss_mb\": null,\n"),
            }
            let _ = writeln!(out, "  \"binary_size_mb\": {},", fmt_f64(binary_size_mb));
            let _ = writeln!(out, "  \"paired_devices_active\": {paired_devices_active}");
            out.push_str("}\n");
            Ok(out)
        }
        OutputFormat::Text => {
            let mut out = String::new();
            let _ = writeln!(out, "Quickmote Diagnostics");
            let _ = writeln!(out, "  Platform       : {}", sanitize_text(&platform));
            let _ = writeln!(out, "  Encoders       : {}", encoders.join(", "));
            let _ = writeln!(out, "  Decoders       : {}", decoders.join(", "));
            let _ = writeln!(
                out,
                "  Tailscale      : {} (peers={}, online={})",
                tailscale.status, tailscale.peer_count, tailscale.online_peers
            );
            match rss_mb {
                Some(mb) => {
                    let _ = writeln!(out, "  Process RSS    : {:.2} MB", mb);
                }
                None => {
                    let _ = writeln!(out, "  Process RSS    : unmeasured");
                }
            }
            let _ = writeln!(out, "  Binary Size    : {:.2} MB", binary_size_mb);
            let _ = writeln!(out, "  Paired Devices : {paired_devices_active}");
            Ok(out)
        }
    }
}

/// Executes the `wake <target>` MVP subcommand, checking the trust store and honestly reporting
/// that Wake-on-LAN is planned for post-MVP release 0.3.
///
/// # Errors
///
/// Returns [`M2Error`] if reading an existing trust store fails.
pub fn run_wake_cli(config: &WakeCliConfig) -> Result<String, M2Error> {
    let matched_device = match resolve_effective_config_dir(config.config_dir.as_deref()) {
        Ok(dir) => {
            let path = dir.join(TRUST_STORE_FILE);
            if path.exists() {
                let store = FileTrustStore::open(path)?;
                store
                    .get_by_id(&config.target)
                    .or_else(|| store.get_by_name(&config.target))
                    .cloned()
            } else {
                None
            }
        }
        Err(_) => None,
    };

    let status = "UNSUPPORTED";
    let planned_release = "0.3";
    let message =
        "Wake-on-LAN is not implemented in the MVP; planned for post-MVP release 0.3 (with optional local-network helper relay).";

    match config.output_format {
        OutputFormat::Json => {
            let mut out = String::new();
            out.push_str("{\n");
            let _ = writeln!(out, "  \"schema_version\": {SCHEMA_VERSION},");
            out.push_str("  \"command\": \"wake\",\n");
            let _ = writeln!(out, "  \"target\": {},", json_quote(&config.target));
            let _ = writeln!(out, "  \"device_found\": {},", matched_device.is_some());
            match &matched_device {
                Some(dev) => {
                    let _ = writeln!(out, "  \"device_id\": {},", json_quote(&dev.device_id));
                    let _ = writeln!(out, "  \"device_name\": {},", json_quote(&dev.name));
                }
                None => {
                    out.push_str("  \"device_id\": null,\n");
                    out.push_str("  \"device_name\": null,\n");
                }
            }
            out.push_str("  \"can_wake\": false,\n");
            let _ = writeln!(out, "  \"status\": {},", json_quote(status));
            let _ = writeln!(
                out,
                "  \"planned_release\": {},",
                json_quote(planned_release)
            );
            let _ = writeln!(out, "  \"message\": {}", json_quote(message));
            out.push_str("}\n");
            Ok(out)
        }
        OutputFormat::Text => {
            let mut out = String::new();
            let _ = writeln!(
                out,
                "Quickmote Wake: {} (device_found={})",
                sanitize_text(&config.target),
                matched_device.is_some()
            );
            let _ = writeln!(out, "  Status          : {status} (can_wake=false)");
            let _ = writeln!(out, "  Planned Release : {planned_release}");
            let _ = writeln!(out, "  Note            : {message}");
            Ok(out)
        }
    }
}

/// Runs the live Milestone M6 end-to-end MVP verification suite (`quickmote-cli verify-mvp`).
///
/// Executes real Quinn QUIC loopback tests for mutual-TLS trust/permissions/revocation,
/// auto-reconnection & host pre-session state restoration, bidirectional UTF-8 clipboard sync,
/// bidirectional Mac <-> Ubuntu input/localization readiness, and live performance/resource
/// measurement with honest `UNVERIFIED` reporting for unmeasured cross-host and GUI-shell items.
///
/// # Errors
///
/// Returns [`M2Error`] if an unexpected fatal runtime error occurs during QUIC loopback execution.
pub async fn run_verify_mvp(config: &VerifyMvpConfig) -> Result<M6VerifyReport, M2Error> {
    let platform = current_platform_id();
    let warnings = Vec::new();

    let trust_and_pairing = verify_trust_and_pairing_live().await?;
    let reconnect_and_restore = verify_reconnect_and_restore_live().await?;
    let clipboard_sync = verify_clipboard_sync_live().await?;
    let bidirectional_readiness = verify_bidirectional_readiness();
    let performance_and_resources = verify_performance_and_resources_live(config).await?;

    let unverified_items = vec![
        "Live cross-host Ubuntu <-> macOS sessions over Tailscale (both directions) require two online tailnet hosts.".to_string(),
        "Live Quickmote vs RustDesk head-to-head click-to-display latency and visual quality comparison over Tailscale requires both hosts and RustDesk.".to_string(),
        "Physical high-speed camera click-to-photon latency measurement is external to software loopback.".to_string(),
        "Locked-screen unlock, headless no-monitor operation, and post-reboot/FileVault OS transitions require dedicated non-destructive test hosts.".to_string(),
        "Idle background daemon RAM/CPU, main-window RAM/open-time, steady-state 1440p60 single-core CPU%, and full desktop installer package size require the packaged desktop app shell.".to_string(),
    ];

    Ok(M6VerifyReport {
        schema_version: SCHEMA_VERSION,
        mode: "verify-mvp".to_string(),
        platform,
        trust_and_pairing,
        reconnect_and_restore,
        clipboard_sync,
        bidirectional_readiness,
        performance_and_resources,
        unverified_items,
        warnings,
    })
}

async fn verify_trust_and_pairing_live() -> Result<M6TrustAndPairingChecks, M2Error> {
    static VERIFY_COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = VERIFY_COUNTER.fetch_add(1, Ordering::Relaxed);
    let base_dir = std::env::temp_dir().join(format!(
        "quickmote-verify-mvp-trust-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&base_dir);
    let host_dir = base_dir.join("host");
    let client_dir = base_dir.join("client");
    let portable_dir = base_dir.join("portable-empty");

    let res = async {
        // 1. Persistent identity stability across reload
        let host_id = load_or_create_identity(
            &StorageMode::Persistent {
                dir: host_dir.clone(),
            },
            "verify-host",
        )?;
        let host_reloaded = load_or_create_identity(
            &StorageMode::Persistent {
                dir: host_dir.clone(),
            },
            "verify-host",
        )?;
        let client_id = load_or_create_identity(
            &StorageMode::Persistent {
                dir: client_dir.clone(),
            },
            "verify-client",
        )?;
        let client_reloaded = load_or_create_identity(
            &StorageMode::Persistent {
                dir: client_dir.clone(),
            },
            "verify-client",
        )?;
        let identity_fingerprint_stable_across_reload = host_id.fingerprint
            == host_reloaded.fingerprint
            && client_id.fingerprint == client_reloaded.fingerprint
            && host_id.fingerprint != client_id.fingerprint;

        // 2. Portable ephemeral mode writes zero files even when a config_dir is provided
        let _ = run_pair_cli(&PairCliConfig {
            config_dir: Some(portable_dir.clone()),
            portable: true,
            action: PairAction::Generate {
                require_approval: false,
                name: "portable-test".to_string(),
                addr: "127.0.0.1:4433".to_string(),
                ttl_secs: DEFAULT_PAIRING_TTL_SECS,
            },
            output_format: OutputFormat::Json,
        })?;
        let _ = run_status_cli(&StatusCliConfig {
            config_dir: Some(portable_dir.clone()),
            portable: true,
            output_format: OutputFormat::Json,
        })?;
        let portable_id =
            load_or_create_identity(&StorageMode::PortableEphemeral, "portable-test")?;
        let portable_writes_zero_files = !portable_id.persistent && !portable_dir.exists();

        // 3. Single-use 5-min pairing code, QR roundtrip, symmetric confirmation code
        let now_secs = 1_700_000_000u64;
        let mut pairing = PairingManager::new();
        let challenge = pairing.issue_code(
            host_id.device_id.clone(),
            "verify-host",
            host_id.fingerprint,
            "127.0.0.1:4433",
            now_secs,
            DEFAULT_PAIRING_TTL_SECS,
        )?;
        let qr_uri = format_qr_payload(&challenge);
        let qr_parsed = parse_qr_payload(&qr_uri)?;
        let qr_ok = qr_parsed.code == challenge.code
            && qr_parsed.host_fingerprint == host_id.fingerprint
            && qr_parsed.host_device_id == host_id.device_id;

        let redeemed_first = pairing
            .redeem_code(challenge.code.as_str(), now_secs + 10)
            .is_ok();
        let replay_rejected = pairing
            .redeem_code(challenge.code.as_str(), now_secs + 11)
            .is_err();
        let pairing_code_single_use_and_qr_verified = qr_ok && redeemed_first && replay_rejected;

        let confirm_a = derive_confirmation_code(&client_id.fingerprint, &host_id.fingerprint);
        let confirm_b = derive_confirmation_code(&host_id.fingerprint, &client_id.fingerprint);
        let symmetric_confirmation_code_verified = confirm_a == confirm_b
            && confirm_a.len() == 6
            && confirm_a.bytes().all(|b| b.is_ascii_digit());

        // 4. Register client in FileTrustStore
        let mut trust = FileTrustStore::open(host_dir.join(TRUST_STORE_FILE))?;
        trust.upsert_device(PairedDevice {
            device_id: client_id.device_id.clone(),
            name: "verify-client".to_string(),
            fingerprint: client_id.fingerprint,
            address: None,
            favorite: false,
            permissions: DevicePermissions::mvp_default(),
            paired_at_secs: now_secs,
            last_seen_secs: Some(now_secs),
            revoked: false,
        })?;

        // 5. Bind mutual-TLS Quinn QUIC server using persistent host identity
        let host_tls =
            EphemeralIdentity::from_der(host_id.cert_der.clone(), host_id.key_der.clone())?;
        let client_tls =
            EphemeralIdentity::from_der(client_id.cert_der.clone(), client_id.key_der.clone())?;
        let unpaired_id =
            load_or_create_identity(&StorageMode::PortableEphemeral, "unpaired-peer")?;
        let unpaired_tls =
            EphemeralIdentity::from_der(unpaired_id.cert_der.clone(), unpaired_id.key_der.clone())?;

        let offer = m6_full_offer();
        let server = QuicVideoServer::bind_with_identity(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            HostStreamConfig {
                offer: offer.clone(),
                video: VideoStreamParams {
                    width: 64,
                    height: 64,
                    fps: 60,
                    encoder_backend: EncoderBackendKind::Fake,
                    hardware_accelerated: false,
                },
                network_policy: NetworkPolicy::TailscaleOrLoopback,
            },
            TransportTimeouts::default(),
            host_tls,
            ClientAuthPolicy::AcceptAnyClientCert,
        )?;
        let addr = server.local_addr()?;
        let server_fp = server.fingerprint();

        // 5a. Full-permission paired client connects
        let trust_snapshot_1 = trust.clone();
        let (host_res_1, client_res_1) = tokio::join!(
            server.accept_session_with_authorizer(move |peer_fp, client_offer| {
                authorize_with_trust_store(&trust_snapshot_1, peer_fp, client_offer)
            }),
            ClientVideoSession::connect_with_identity(
                addr,
                ClientConnectConfig {
                    offer: offer.clone(),
                    preferred_width: 64,
                    preferred_height: 64,
                    preferred_fps: 60,
                    network_policy: NetworkPolicy::TailscaleOrLoopback,
                    trust_policy: TrustPolicy::PinnedFingerprint(server_fp),
                    reassembler: FrameReassemblerConfig::low_latency(),
                },
                TransportTimeouts::default(),
                Some(&client_tls),
            )
        );
        let full_permission_mtls_session_verified = match (host_res_1, client_res_1) {
            (Ok(host_sess), Ok(client_sess)) => {
                let fp_matches = host_sess
                    .peer_fingerprint()
                    .is_some_and(|fp| fp.as_bytes() == client_id.fingerprint.as_bytes());
                let perms_ok = host_sess.input_enabled()
                    && host_sess.clipboard_enabled()
                    && client_sess.input_enabled()
                    && client_sess.clipboard_enabled();
                client_sess.close();
                host_sess.close();
                fp_matches && perms_ok
            }
            _ => false,
        };

        // 5b. Restrict to view_only -> strips input & clipboard
        trust.set_permissions(&client_id.device_id, DevicePermissions::view_only())?;
        let trust_snapshot_2 = trust.clone();
        let (host_res_2, client_res_2) = tokio::join!(
            server.accept_session_with_authorizer(move |peer_fp, client_offer| {
                authorize_with_trust_store(&trust_snapshot_2, peer_fp, client_offer)
            }),
            ClientVideoSession::connect_with_identity(
                addr,
                ClientConnectConfig {
                    offer: offer.clone(),
                    preferred_width: 64,
                    preferred_height: 64,
                    preferred_fps: 60,
                    network_policy: NetworkPolicy::TailscaleOrLoopback,
                    trust_policy: TrustPolicy::PinnedFingerprint(server_fp),
                    reassembler: FrameReassemblerConfig::low_latency(),
                },
                TransportTimeouts::default(),
                Some(&client_tls),
            )
        );
        let view_only_strips_input_and_clipboard = match (host_res_2, client_res_2) {
            (Ok(host_sess), Ok(client_sess)) => {
                let stripped = !host_sess.input_enabled()
                    && !host_sess.clipboard_enabled()
                    && !client_sess.input_enabled()
                    && !client_sess.clipboard_enabled();
                client_sess.close();
                host_sess.close();
                stripped
            }
            _ => false,
        };

        // 5c. Revoke client -> AccessDenied on both host and client
        trust.revoke(&client_id.device_id)?;
        let trust_snapshot_3 = trust.clone();
        let (host_res_3, client_res_3) = tokio::join!(
            server.accept_session_with_authorizer(move |peer_fp, client_offer| {
                authorize_with_trust_store(&trust_snapshot_3, peer_fp, client_offer)
            }),
            ClientVideoSession::connect_with_identity(
                addr,
                ClientConnectConfig {
                    offer: offer.clone(),
                    preferred_width: 64,
                    preferred_height: 64,
                    preferred_fps: 60,
                    network_policy: NetworkPolicy::TailscaleOrLoopback,
                    trust_policy: TrustPolicy::PinnedFingerprint(server_fp),
                    reassembler: FrameReassemblerConfig::low_latency(),
                },
                TransportTimeouts::default(),
                Some(&client_tls),
            )
        );
        let revoked_client_rejected_access_denied =
            matches!(host_res_3, Err(TransportError::AccessDenied(_)))
                && matches!(client_res_3, Err(TransportError::AccessDenied(_)));

        // 5d. Unpaired client -> AccessDenied on both host and client
        let trust_snapshot_4 = trust.clone();
        let (host_res_4, client_res_4) = tokio::join!(
            server.accept_session_with_authorizer(move |peer_fp, client_offer| {
                authorize_with_trust_store(&trust_snapshot_4, peer_fp, client_offer)
            }),
            ClientVideoSession::connect_with_identity(
                addr,
                ClientConnectConfig {
                    offer,
                    preferred_width: 64,
                    preferred_height: 64,
                    preferred_fps: 60,
                    network_policy: NetworkPolicy::TailscaleOrLoopback,
                    trust_policy: TrustPolicy::PinnedFingerprint(server_fp),
                    reassembler: FrameReassemblerConfig::low_latency(),
                },
                TransportTimeouts::default(),
                Some(&unpaired_tls),
            )
        );
        let unpaired_client_rejected_access_denied =
            matches!(host_res_4, Err(TransportError::AccessDenied(_)))
                && matches!(client_res_4, Err(TransportError::AccessDenied(_)));

        server.close();

        Ok(M6TrustAndPairingChecks {
            identity_fingerprint_stable_across_reload,
            portable_writes_zero_files,
            pairing_code_single_use_and_qr_verified,
            symmetric_confirmation_code_verified,
            full_permission_mtls_session_verified,
            view_only_strips_input_and_clipboard,
            revoked_client_rejected_access_denied,
            unpaired_client_rejected_access_denied,
        })
    }
    .await;

    let _ = fs::remove_dir_all(&base_dir);
    res
}

async fn verify_reconnect_and_restore_live() -> Result<M6ReconnectAndRestoreChecks, M2Error> {
    let original_layout = DisplayLayoutSnapshot {
        displays: vec![DisplayMode {
            display_id: "DP-1".to_string(),
            width: 2560,
            height: 1440,
            scale_percent: 100,
            refresh_hz: 60,
            primary: true,
        }],
    };
    let session_layout = DisplayLayoutSnapshot {
        displays: vec![DisplayMode {
            display_id: "DP-1".to_string(),
            width: 1920,
            height: 1080,
            scale_percent: 100,
            refresh_hz: 60,
            primary: true,
        }],
    };
    let pre_state = PreSessionState {
        was_locked: true,
        display_layout: original_layout.clone(),
        preserve_open_apps: true,
        keep_user_signed_in: true,
    };

    let backend = FakeHostStateBackend::new(pre_state.clone());
    let mut lifecycle = HostLifecycleManager::new(
        backend,
        HostRestoreSettings::default(),
        DEFAULT_RESTORE_GRACE_WINDOW,
    );
    lifecycle.on_session_start("client-1", Some(&session_layout))?;

    // Live QUIC server for disconnect + reconnect + SessionCancel
    let offer = m6_full_offer();
    let server = QuicVideoServer::bind(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        HostStreamConfig {
            offer: offer.clone(),
            video: VideoStreamParams {
                width: 64,
                height: 64,
                fps: 60,
                encoder_backend: EncoderBackendKind::Fake,
                hardware_accelerated: false,
            },
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )?;
    let addr = server.local_addr()?;
    let fp = server.fingerprint();

    // Initial connection -> disconnect -> reconnect within 120s grace window
    let (host_1, client_1) = tokio::try_join!(
        server.accept_session(),
        ClientVideoSession::connect(
            addr,
            ClientConnectConfig {
                offer: offer.clone(),
                preferred_width: 64,
                preferred_height: 64,
                preferred_fps: 60,
                network_policy: NetworkPolicy::TailscaleOrLoopback,
                trust_policy: TrustPolicy::PinnedFingerprint(fp),
                reassembler: FrameReassemblerConfig::low_latency(),
            },
        )
    )?;
    client_1.close();
    host_1.close();

    let mut reconnect = ReconnectController::new(ReconnectPolicy::default());
    reconnect.on_disconnect(1_000);
    let decision = reconnect.poll(1_000);
    lifecycle.on_client_disconnected(1_000);

    // Reconnect within grace window (e.g. 5s later) over live QUIC
    let (mut host_2, mut client_2) = tokio::try_join!(
        server.accept_session(),
        ClientVideoSession::connect(
            addr,
            ClientConnectConfig {
                offer,
                preferred_width: 64,
                preferred_height: 64,
                preferred_fps: 60,
                network_policy: NetworkPolicy::TailscaleOrLoopback,
                trust_policy: TrustPolicy::PinnedFingerprint(fp),
                reassembler: FrameReassemblerConfig::low_latency(),
            },
        )
    )?;
    let resumed = lifecycle.on_client_reconnected("client-1", 6_000)?;
    reconnect.on_reconnected();
    let reconnect_within_grace_preserves_state =
        matches!(decision, ReconnectDecision::AttemptNow { attempt: 1, .. })
            && resumed
            && lifecycle.backend().restored_layouts.is_empty()
            && lifecycle.backend().lock_calls == 0;

    // Live SessionCancel from client -> host receives -> immediate restore & relock
    let (cancel_send, host_event) = tokio::try_join!(
        client_2.send_session_cancel("user cancelled"),
        host_2.handle_control_once()
    )?;
    let () = cancel_send;
    let cancel_received = host_event.session_cancel_reason() == Some("user cancelled");
    let cancel_outcome = lifecycle.on_client_cancelled()?;

    client_2.close();
    host_2.close();
    server.close();

    let (session_cancel_restores_layout_and_relocks, preserved_apps_and_kept_signed_in) =
        match cancel_outcome {
            Some(outcome) => (
                cancel_received
                    && outcome.trigger == RestoreTrigger::ClientCancelled
                    && outcome.restored_layout
                    && outcome.relocked_screen
                    && lifecycle.backend().restored_layouts == vec![original_layout.clone()]
                    && lifecycle.backend().lock_calls == 1,
                outcome.preserved_apps
                    && outcome.kept_user_signed_in
                    && !lifecycle.backend().apps_terminated
                    && !lifecycle.backend().signed_out,
            ),
            None => (false, false),
        };

    // 120s disconnect timeout restores state even without cancel
    let mut timeout_lifecycle = HostLifecycleManager::with_default_grace(
        FakeHostStateBackend::new(pre_state),
        HostRestoreSettings::default(),
    );
    timeout_lifecycle.on_session_start("client-2", Some(&session_layout))?;
    timeout_lifecycle.on_client_disconnected(10_000);
    let before_expiry = timeout_lifecycle.poll_timeout(129_999)?;
    let at_expiry = timeout_lifecycle.poll_timeout(130_000)?;
    let disconnect_timeout_restores_without_cancel = before_expiry.is_none()
        && matches!(
            at_expiry,
            Some(outcome)
                if outcome.trigger == RestoreTrigger::DisconnectTimeout
                    && outcome.restored_layout
                    && outcome.relocked_screen
                    && outcome.preserved_apps
                    && outcome.kept_user_signed_in
        );

    // Client ReconnectController::cancel() immediately halts retries
    let mut cancel_ctrl = ReconnectController::new(ReconnectPolicy::default());
    cancel_ctrl.on_disconnect(5_000);
    cancel_ctrl.cancel();
    let client_cancel_halts_retries_immediately =
        cancel_ctrl.poll(5_000) == ReconnectDecision::StoppedCancelled;

    Ok(M6ReconnectAndRestoreChecks {
        reconnect_within_grace_preserves_state,
        session_cancel_restores_layout_and_relocks,
        preserved_apps_and_kept_signed_in,
        disconnect_timeout_restores_without_cancel,
        client_cancel_halts_retries_immediately,
    })
}

async fn verify_clipboard_sync_live() -> Result<M6ClipboardSyncChecks, M2Error> {
    let offer = m6_full_offer();
    let server = QuicVideoServer::bind(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        HostStreamConfig {
            offer: offer.clone(),
            video: VideoStreamParams {
                width: 64,
                height: 64,
                fps: 60,
                encoder_backend: EncoderBackendKind::Fake,
                hardware_accelerated: false,
            },
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )?;
    let addr = server.local_addr()?;
    let fp = server.fingerprint();

    let (host_session, client_session) = tokio::try_join!(
        server.accept_session(),
        ClientVideoSession::connect(
            addr,
            ClientConnectConfig {
                offer,
                preferred_width: 64,
                preferred_height: 64,
                preferred_fps: 60,
                network_policy: NetworkPolicy::TailscaleOrLoopback,
                trust_policy: TrustPolicy::PinnedFingerprint(fp),
                reassembler: FrameReassemblerConfig::low_latency(),
            },
        )
    )?;

    let (mut host_chan, mut client_chan) = tokio::try_join!(
        host_session.accept_clipboard_channel(),
        client_session.open_clipboard_channel()
    )?;

    let mut client_engine = ClipboardSyncEngine::new(FakeClipboardBackend::new(None), 1, true);
    let mut host_engine = ClipboardSyncEngine::new(FakeClipboardBackend::new(None), 2, true);

    // Client -> Host Polish UTF-8
    let client_text = "Quickmote MVP: zażółć gęślą jaźń";
    client_engine
        .backend_mut()
        .set_external_text(Some(client_text.to_string()));
    let c2h_update = client_engine
        .poll_local_change()?
        .ok_or_else(|| M2Error::Cli("expected client clipboard change".to_string()))?;

    let ((), host_msg) = tokio::try_join!(
        client_chan.send_text_update(c2h_update.seq, c2h_update.origin_id, c2h_update.text),
        host_chan.recv_message()
    )?;
    let client_to_host_polish_utf8_verified = match host_msg {
        ClipboardMessage::TextUpdate {
            seq,
            origin_id,
            text,
        } => {
            let applied = host_engine.apply_remote_update(seq, origin_id, &text)?;
            applied && host_engine.backend().current_text.as_deref() == Some(client_text)
        }
    };
    let host_no_echo = host_engine.poll_local_change()?.is_none();

    // Host -> Client Polish UTF-8
    let host_text = "Host reply: ĄĆĘŁŃÓŚŹŻ";
    host_engine
        .backend_mut()
        .set_external_text(Some(host_text.to_string()));
    let h2c_update = host_engine
        .poll_local_change()?
        .ok_or_else(|| M2Error::Cli("expected host clipboard change".to_string()))?;

    let ((), client_msg) = tokio::try_join!(
        host_chan.send_text_update(h2c_update.seq, h2c_update.origin_id, h2c_update.text),
        client_chan.recv_message()
    )?;
    let host_to_client_polish_utf8_verified = match client_msg {
        ClipboardMessage::TextUpdate {
            seq,
            origin_id,
            text,
        } => {
            let applied = client_engine.apply_remote_update(seq, origin_id, &text)?;
            applied && client_engine.backend().current_text.as_deref() == Some(host_text)
        }
    };
    let client_no_echo = client_engine.poll_local_change()?.is_none();

    let _ = client_chan.finish();
    let _ = host_chan.finish();
    client_session.close();
    host_session.close();
    server.close();

    Ok(M6ClipboardSyncChecks {
        client_to_host_polish_utf8_verified,
        host_to_client_polish_utf8_verified,
        zero_echo_loop_verified: host_no_echo && client_no_echo,
    })
}

fn verify_bidirectional_readiness() -> M6BidirectionalReadinessChecks {
    // Mac -> Ubuntu: Cmd+C -> Ctrl+C, Polish ą / ł
    let mut mac_to_linux = InputTranslator::new(KeyMappingMode::AutoTranslate);
    let mac_cmd_c = mac_to_linux.translate_key(&MacKeyInput {
        mac_keycode: mac::VK_ANSI_C,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::SUPER,
        characters: Some("c".to_string()),
    });
    let mac_cmd_c_ok = mac_cmd_c.iter().any(|ev| {
        matches!(
            ev,
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_C,
                state: KeyState::Pressed,
                modifiers,
            } if modifiers.contains(ModifierFlags::CTRL) && !modifiers.contains(ModifierFlags::SUPER)
        )
    });
    mac_to_linux.reset();

    let mac_polish_a = mac_to_linux.translate_key(&MacKeyInput {
        mac_keycode: mac::VK_ANSI_A,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::ALT,
        characters: Some("ą".to_string()),
    });
    let mac_polish_l = mac_to_linux.translate_key(&MacKeyInput {
        mac_keycode: mac::VK_ANSI_L,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::ALT,
        characters: Some("ł".to_string()),
    });
    let mac_polish_ok = mac_polish_a
        == [InputEventPayload::UnicodeText {
            text: "ą".to_string(),
        }]
        && mac_polish_l
            == [InputEventPayload::UnicodeText {
                text: "ł".to_string(),
            }];

    // Ubuntu -> Mac: Ctrl+C -> Cmd+C, Polish ą / ł
    let mut linux_to_mac = LinuxToMacInputTranslator::new(LinuxKeyMappingMode::AutoTranslate);
    let linux_ctrl_c = linux_to_mac.translate_key(&LinuxKeyInput {
        evdev_code: evdev::KEY_C,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::CTRL,
        characters: Some("c".to_string()),
    });
    let linux_ctrl_c_ok = linux_ctrl_c.iter().any(|ev| {
        matches!(
            ev,
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_C,
                state: KeyState::Pressed,
                modifiers,
            } if modifiers.contains(ModifierFlags::SUPER) && !modifiers.contains(ModifierFlags::CTRL)
        )
    });
    linux_to_mac.reset();

    let linux_polish_a = linux_to_mac.translate_key(&LinuxKeyInput {
        evdev_code: evdev::KEY_A,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::ALT_GR,
        characters: Some("ą".to_string()),
    });
    let linux_polish_l = linux_to_mac.translate_key(&LinuxKeyInput {
        evdev_code: evdev::KEY_L,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::ALT_GR,
        characters: Some("ł".to_string()),
    });
    let linux_polish_ok = linux_polish_a
        == [InputEventPayload::UnicodeText {
            text: "ą".to_string(),
        }]
        && linux_polish_l
            == [InputEventPayload::UnicodeText {
                text: "ł".to_string(),
            }];

    // Viewer EN/PL localization availability (verify BOTH Linux GTK4 and macOS SwiftUI EN/PL sources)
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .unwrap_or_else(|| Path::new("."));
    let linux_core_path = workspace_root.join("apps/linux-viewer/viewer_core.py");
    let mac_l10n_path =
        workspace_root.join("apps/macos-viewer/Sources/QuickmoteViewerCore/Localization.swift");
    let linux_l10n_ok = resolve_linux_viewer_script(None).is_ok()
        && fs::read_to_string(&linux_core_path)
            .is_ok_and(|src| src.contains("\"pl\"") && src.contains("\"en\""));
    let mac_l10n_ok = fs::read_to_string(&mac_l10n_path)
        .is_ok_and(|src| src.contains("case pl") && src.contains("case en"));
    let viewers_en_pl_localization_available = linux_l10n_ok && mac_l10n_ok;

    M6BidirectionalReadinessChecks {
        mac_to_linux_cmd_c_and_polish_verified: mac_cmd_c_ok && mac_polish_ok,
        linux_to_mac_ctrl_c_and_polish_verified: linux_ctrl_c_ok && linux_polish_ok,
        viewers_en_pl_localization_available,
    }
}

async fn verify_performance_and_resources_live(
    config: &VerifyMvpConfig,
) -> Result<M6PerformanceAndResourcesSummary, M2Error> {
    // 1. Live time-to-usable-desktop + loopback FPS + dropped frame %
    let (time_to_usable_ms, achieved_fps, dropped_frame_pct) =
        measure_time_to_usable_and_loopback(config).await?;

    // 2. Live click-to-display latency benchmark using hardware-first Auto encoder/decoder
    let click_cfg = ClickLatencyBenchConfig {
        width: config.width,
        height: config.height,
        fps: config.fps,
        clicks: config.clicks,
        encoder: EncoderChoice::Auto,
        decoder: DecoderChoice::Auto,
        bitrate_kbps: config.bitrate_kbps,
        timeout_ms: 1000,
        color_threshold: 80.0,
        pace_realtime: config.pace_realtime,
        connect: None,
        fingerprint: None,
        allow_loopback: true,
        output_format: OutputFormat::Json,
    };
    let click_report = run_click_latency_bench(&click_cfg).await?;

    // 3. Live process RSS and executable binary size
    let process_rss_mb = measure_current_process_rss_mb();
    let binary_size_mb = measure_current_binary_size_mb()?;

    // 4. Evaluate MVP performance and resource targets (honestly leaving unmeasured items Unverified)
    let observed_perf = ObservedPerformance {
        width: config.width,
        height: config.height,
        fps: Some(achieved_fps),
        click_p50_ms: Some(click_report.click_latency.latency_ms.p50),
        click_p95_ms: Some(click_report.click_latency.latency_ms.p95),
        click_p99_ms: Some(click_report.click_latency.latency_ms.p99),
        time_to_usable_ms: Some(time_to_usable_ms),
        dropped_frame_pct: Some(dropped_frame_pct),
    };
    let performance_evaluations =
        evaluate_performance_targets(&MvpPerformanceTargets::default(), &observed_perf);

    let session_1440p_ram_mb = if config.width >= 2560 && config.height >= 1440 {
        process_rss_mb
    } else {
        None
    };
    let observed_resources = ObservedResources {
        idle_ram_mb: None,
        idle_cpu_pct: None,
        main_window_ram_mb: None,
        session_1440p_ram_mb,
        session_1440p_cpu_pct: None,
        installed_size_mb: Some(binary_size_mb),
        window_open_ms: None,
    };
    let resource_evaluations =
        evaluate_resource_targets(&MvpResourceTargets::default(), &observed_resources);

    Ok(M6PerformanceAndResourcesSummary {
        width: config.width,
        height: config.height,
        target_fps: config.fps,
        codec: click_report.codec,
        encoder_backend: click_report.encoder_backend,
        decoder_backend: click_report.decoder_backend,
        encoder_hardware_accelerated: click_report.encoder_hardware_accelerated,
        decoder_hardware_accelerated: click_report.decoder_hardware_accelerated,
        time_to_usable_ms,
        achieved_fps,
        dropped_frame_pct,
        click_p50_ms: click_report.click_latency.latency_ms.p50,
        click_p95_ms: click_report.click_latency.latency_ms.p95,
        click_p99_ms: click_report.click_latency.latency_ms.p99,
        click_timeouts: click_report.click_latency.clicks_timed_out,
        process_rss_mb,
        binary_size_mb,
        performance_evaluations,
        resource_evaluations,
    })
}

async fn measure_time_to_usable_and_loopback(
    config: &VerifyMvpConfig,
) -> Result<(f64, f64, f64), M2Error> {
    let dimensions = VideoDimensions::new(config.width, config.height)?;
    let capture_format = preferred_wayland_capture_format(config.width, config.height);
    let mut source = SyntheticFrameSource::new(SyntheticSourceConfig {
        width: config.width,
        height: config.height,
        fps: config.fps,
        pixel_format: capture_format,
        max_frames: Some(config.frames),
        pace_realtime: config.pace_realtime,
    })?;

    let input_format = match source.source_info().pixel_format {
        CapturePixelFormat::Bgra8 => PixelFormat::Bgra8,
        CapturePixelFormat::Rgb24 => PixelFormat::Rgb24,
        CapturePixelFormat::Nv12 => PixelFormat::Nv12,
    };
    let enc_cfg = EncoderConfig {
        dimensions,
        fps: config.fps,
        bitrate_kbps: config.bitrate_kbps,
        keyframe_interval: host_keyframe_interval(config.fps),
        input_format,
        vaapi_device: None,
    };
    let BuiltEncoder {
        mut encoder,
        negotiated: negotiated_encoder,
        ..
    } = build_encoder(EncoderChoice::Auto, enc_cfg)?;

    let video_params = VideoStreamParams {
        width: config.width,
        height: config.height,
        fps: config.fps,
        encoder_backend: negotiated_encoder.backend,
        hardware_accelerated: negotiated_encoder.backend.is_hardware(),
    };
    let offer = negotiation_offer_for_codec(true, true, negotiated_encoder.codec);

    let server = QuicVideoServer::bind(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        HostStreamConfig {
            offer: offer.clone(),
            video: video_params,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
        },
    )?;
    let addr = server.local_addr()?;
    let fp = server.fingerprint();

    let total_frames = config.frames;
    let host_task = tokio::spawn(async move {
        let mut session = server.accept_session().await?;
        let (pkt_tx, mut pkt_rx) = tokio::sync::mpsc::channel(4);
        let producer = tokio::task::spawn_blocking(move || -> Result<(), M2Error> {
            let mut produced = 0u64;
            while produced < total_frames {
                match source.next_frame() {
                    Ok(captured) => {
                        let raw = RawFrame {
                            sequence: captured.sequence,
                            dimensions,
                            pixel_format: input_format,
                            timestamps: FrameTimestamps {
                                capture_start_us: captured.capture_start_us,
                                capture_done_us: captured.capture_done_us,
                            },
                            data: captured.data,
                        };
                        let packets = encoder.encode(&raw)?;
                        for pkt in packets {
                            if pkt_tx.blocking_send(pkt).is_err() {
                                return Ok(());
                            }
                            produced = produced.saturating_add(1);
                        }
                    }
                    Err(quickmote_capture::CaptureError::EndOfStream) => break,
                    Err(err) => return Err(M2Error::Capture(err)),
                }
            }
            if let Ok(trailing) = encoder.finish() {
                for pkt in trailing {
                    let _ = pkt_tx.blocking_send(pkt);
                }
            }
            Ok(())
        });

        let mut sent = 0u64;
        while let Some(pkt) = pkt_rx.recv().await {
            session.send_video_packet_paced(&pkt).await?;
            sent = sent.saturating_add(1);
        }
        producer
            .await
            .map_err(|err| M2Error::Cli(format!("verify-mvp producer panicked: {err}")))??;
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = session.send_session_end("loopback done").await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        session.close();
        server.close();
        Ok::<u64, M2Error>(sent)
    });

    let connect_start = Instant::now();
    let mut client = ClientVideoSession::connect(
        addr,
        ClientConnectConfig {
            offer,
            preferred_width: config.width,
            preferred_height: config.height,
            preferred_fps: config.fps,
            network_policy: NetworkPolicy::TailscaleOrLoopback,
            trust_policy: TrustPolicy::PinnedFingerprint(fp),
            reassembler: FrameReassemblerConfig::low_latency(),
        },
    )
    .await?;

    let stream_start = Instant::now();
    let negotiated_codec = client.negotiated().codec;
    let host_encoder_backend = client.video_params().encoder_backend;
    // Match the loopback benchmark's capture format. The headless consumer needs no
    // BGRA conversion, which can dominate the first VideoToolbox decode on macOS.
    let mut decoder = build_decoder_with_format_and_codec(
        DecoderChoice::Auto,
        dimensions,
        input_format,
        negotiated_codec,
    )?;

    let mut first_decode_at = None;
    let mut last_decode_at = stream_start;
    let mut frames_decoded = 0u64;
    let mut frames_dropped = 0u64;
    let mut record_frames = |decoded: &[DecodedFrame]| -> Result<(), M2Error> {
        for frame in decoded {
            frame.validate()?;
            let now = Instant::now();
            first_decode_at.get_or_insert(now);
            last_decode_at = now;
            frames_decoded = frames_decoded.saturating_add(1);
        }
        Ok(())
    };

    while let ClientRecvEvent::Frame { frame, dropped, .. } = client.recv_next_frame().await? {
        frames_dropped = frames_dropped.saturating_add(dropped.len() as u64);
        let packet = frame.into_encoded_packet(negotiated_codec, host_encoder_backend);
        record_frames(&decoder.decode(&packet)?)?;
    }
    record_frames(&decoder.flush()?)?;
    client.close();

    let frames_sent = host_task
        .await
        .map_err(|err| M2Error::Cli(format!("verify-mvp host task panicked: {err}")))??;

    let first = first_decode_at.ok_or_else(|| {
        M2Error::Cli("verify-mvp loopback ended without a decoded frame".to_string())
    })?;
    let ttu_ms = first.duration_since(connect_start).as_secs_f64() * 1000.0;
    let stream_secs = last_decode_at
        .duration_since(stream_start)
        .as_secs_f64()
        .max(0.001);
    let achieved_fps = frames_decoded as f64 / stream_secs;
    let total_expected = frames_sent.max(frames_decoded + frames_dropped).max(1);
    let dropped_pct = (frames_dropped as f64 / total_expected as f64) * 100.0;

    Ok((ttu_ms, achieved_fps, dropped_pct))
}

/// Formats an [`M6VerifyReport`] as plain text or sanitized RFC 8259 JSON.
#[must_use]
pub fn format_m6_verify_report(report: &M6VerifyReport, format: OutputFormat) -> String {
    match format {
        OutputFormat::Text => render_m6_verify_text(report),
        OutputFormat::Json => render_m6_verify_json(report),
    }
}

/// Renders an [`M6VerifyReport`] as a concise human-readable English text report.
#[must_use]
pub fn render_m6_verify_text(report: &M6VerifyReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Quickmote M6 Complete MVP Verification Report");
    let _ = writeln!(out, "=============================================");
    let _ = writeln!(
        out,
        "Platform               : {}",
        sanitize_text(&report.platform)
    );
    let _ = writeln!(
        out,
        "Trust & Pairing        : {}",
        pass_fail_label(report.trust_and_pairing.all_passed())
    );
    let _ = writeln!(
        out,
        "Reconnect & Restore    : {}",
        pass_fail_label(report.reconnect_and_restore.all_passed())
    );
    let _ = writeln!(
        out,
        "Clipboard Sync (QUIC)  : {}",
        pass_fail_label(report.clipboard_sync.all_passed())
    );
    let _ = writeln!(
        out,
        "Bidirectional Input/UI : {}",
        pass_fail_label(report.bidirectional_readiness.all_passed())
    );
    let pr = &report.performance_and_resources;
    let _ = writeln!(
        out,
        "Loopback Pipeline      : {}x{}@{} ({} / {} -> {})",
        pr.width, pr.height, pr.target_fps, pr.codec, pr.encoder_backend, pr.decoder_backend
    );
    let _ = writeln!(
        out,
        "Time to Usable Desktop : {:.3} ms (target < 1000 ms)",
        pr.time_to_usable_ms
    );
    let _ = writeln!(
        out,
        "Loopback Throughput    : {:.2} FPS, dropped {:.2}%",
        pr.achieved_fps, pr.dropped_frame_pct
    );
    let _ = writeln!(
        out,
        "Click Latency P50/95/99: {:.3} / {:.3} / {:.3} ms (timeouts={})",
        pr.click_p50_ms, pr.click_p95_ms, pr.click_p99_ms, pr.click_timeouts
    );
    let _ = writeln!(
        out,
        "Binary Size / RSS      : {:.2} MB / {}",
        pr.binary_size_mb,
        pr.process_rss_mb
            .map_or_else(|| "unmeasured".to_string(), |mb| format!("{mb:.2} MB"))
    );
    let _ = writeln!(out, "\nMVP Target Evaluations:");
    for ev in pr
        .performance_evaluations
        .iter()
        .chain(pr.resource_evaluations.iter())
    {
        let _ = writeln!(
            out,
            "  [{:<10}] {} | observed={} | target={}",
            target_status_str(ev.status),
            sanitize_text(&ev.metric),
            sanitize_text(&ev.observed),
            sanitize_text(&ev.target)
        );
    }
    let _ = writeln!(
        out,
        "\nUNVERIFIED Items ({}):",
        report.unverified_items.len()
    );
    for item in &report.unverified_items {
        let _ = writeln!(out, "  - {}", sanitize_text(item));
    }
    out
}

/// Renders an [`M6VerifyReport`] as deterministic, sanitized RFC 8259 JSON.
#[must_use]
pub fn render_m6_verify_json(report: &M6VerifyReport) -> String {
    let tp = &report.trust_and_pairing;
    let rr = &report.reconnect_and_restore;
    let cb = &report.clipboard_sync;
    let bi = &report.bidirectional_readiness;
    let pr = &report.performance_and_resources;

    let mut out = String::new();
    out.push_str("{\n");
    let _ = writeln!(out, "  \"schema_version\": {},", report.schema_version);
    let _ = writeln!(out, "  \"mode\": {},", json_quote(&report.mode));
    let _ = writeln!(out, "  \"platform\": {},", json_quote(&report.platform));

    out.push_str("  \"trust_and_pairing\": {\n");
    let _ = writeln!(out, "    \"all_passed\": {},", tp.all_passed());
    let _ = writeln!(
        out,
        "    \"identity_fingerprint_stable_across_reload\": {},",
        tp.identity_fingerprint_stable_across_reload
    );
    let _ = writeln!(
        out,
        "    \"portable_writes_zero_files\": {},",
        tp.portable_writes_zero_files
    );
    let _ = writeln!(
        out,
        "    \"pairing_code_single_use_and_qr_verified\": {},",
        tp.pairing_code_single_use_and_qr_verified
    );
    let _ = writeln!(
        out,
        "    \"symmetric_confirmation_code_verified\": {},",
        tp.symmetric_confirmation_code_verified
    );
    let _ = writeln!(
        out,
        "    \"full_permission_mtls_session_verified\": {},",
        tp.full_permission_mtls_session_verified
    );
    let _ = writeln!(
        out,
        "    \"view_only_strips_input_and_clipboard\": {},",
        tp.view_only_strips_input_and_clipboard
    );
    let _ = writeln!(
        out,
        "    \"revoked_client_rejected_access_denied\": {},",
        tp.revoked_client_rejected_access_denied
    );
    let _ = writeln!(
        out,
        "    \"unpaired_client_rejected_access_denied\": {}",
        tp.unpaired_client_rejected_access_denied
    );
    out.push_str("  },\n");

    out.push_str("  \"reconnect_and_restore\": {\n");
    let _ = writeln!(out, "    \"all_passed\": {},", rr.all_passed());
    let _ = writeln!(
        out,
        "    \"reconnect_within_grace_preserves_state\": {},",
        rr.reconnect_within_grace_preserves_state
    );
    let _ = writeln!(
        out,
        "    \"session_cancel_restores_layout_and_relocks\": {},",
        rr.session_cancel_restores_layout_and_relocks
    );
    let _ = writeln!(
        out,
        "    \"preserved_apps_and_kept_signed_in\": {},",
        rr.preserved_apps_and_kept_signed_in
    );
    let _ = writeln!(
        out,
        "    \"disconnect_timeout_restores_without_cancel\": {},",
        rr.disconnect_timeout_restores_without_cancel
    );
    let _ = writeln!(
        out,
        "    \"client_cancel_halts_retries_immediately\": {}",
        rr.client_cancel_halts_retries_immediately
    );
    out.push_str("  },\n");

    out.push_str("  \"clipboard_sync\": {\n");
    let _ = writeln!(out, "    \"all_passed\": {},", cb.all_passed());
    let _ = writeln!(
        out,
        "    \"client_to_host_polish_utf8_verified\": {},",
        cb.client_to_host_polish_utf8_verified
    );
    let _ = writeln!(
        out,
        "    \"host_to_client_polish_utf8_verified\": {},",
        cb.host_to_client_polish_utf8_verified
    );
    let _ = writeln!(
        out,
        "    \"zero_echo_loop_verified\": {}",
        cb.zero_echo_loop_verified
    );
    out.push_str("  },\n");

    out.push_str("  \"bidirectional_readiness\": {\n");
    let _ = writeln!(out, "    \"all_passed\": {},", bi.all_passed());
    let _ = writeln!(
        out,
        "    \"mac_to_linux_cmd_c_and_polish_verified\": {},",
        bi.mac_to_linux_cmd_c_and_polish_verified
    );
    let _ = writeln!(
        out,
        "    \"linux_to_mac_ctrl_c_and_polish_verified\": {},",
        bi.linux_to_mac_ctrl_c_and_polish_verified
    );
    let _ = writeln!(
        out,
        "    \"viewers_en_pl_localization_available\": {}",
        bi.viewers_en_pl_localization_available
    );
    out.push_str("  },\n");

    out.push_str("  \"performance_and_resources\": {\n");
    let _ = writeln!(out, "    \"width\": {},", pr.width);
    let _ = writeln!(out, "    \"height\": {},", pr.height);
    let _ = writeln!(out, "    \"target_fps\": {},", pr.target_fps);
    let _ = writeln!(out, "    \"codec\": {},", json_quote(&pr.codec));
    let _ = writeln!(
        out,
        "    \"encoder_backend\": {},",
        json_quote(&pr.encoder_backend)
    );
    let _ = writeln!(
        out,
        "    \"decoder_backend\": {},",
        json_quote(&pr.decoder_backend)
    );
    let _ = writeln!(
        out,
        "    \"encoder_hardware_accelerated\": {},",
        pr.encoder_hardware_accelerated
    );
    let _ = writeln!(
        out,
        "    \"decoder_hardware_accelerated\": {},",
        pr.decoder_hardware_accelerated
    );
    let _ = writeln!(
        out,
        "    \"time_to_usable_ms\": {},",
        fmt_f64(pr.time_to_usable_ms)
    );
    let _ = writeln!(out, "    \"achieved_fps\": {},", fmt_f64(pr.achieved_fps));
    let _ = writeln!(
        out,
        "    \"dropped_frame_pct\": {},",
        fmt_f64(pr.dropped_frame_pct)
    );
    let _ = writeln!(out, "    \"click_p50_ms\": {},", fmt_f64(pr.click_p50_ms));
    let _ = writeln!(out, "    \"click_p95_ms\": {},", fmt_f64(pr.click_p95_ms));
    let _ = writeln!(out, "    \"click_p99_ms\": {},", fmt_f64(pr.click_p99_ms));
    let _ = writeln!(out, "    \"click_timeouts\": {},", pr.click_timeouts);
    match pr.process_rss_mb {
        Some(mb) => {
            let _ = writeln!(out, "    \"process_rss_mb\": {},", fmt_f64(mb));
        }
        None => out.push_str("    \"process_rss_mb\": null,\n"),
    }
    let _ = writeln!(
        out,
        "    \"binary_size_mb\": {},",
        fmt_f64(pr.binary_size_mb)
    );
    out.push_str("    \"performance_evaluations\": ");
    write_evaluations_json(&mut out, &pr.performance_evaluations);
    out.push_str(",\n");
    out.push_str("    \"resource_evaluations\": ");
    write_evaluations_json(&mut out, &pr.resource_evaluations);
    out.push('\n');
    out.push_str("  },\n");

    out.push_str("  \"unverified_items\": [");
    if !report.unverified_items.is_empty() {
        out.push('\n');
        for (idx, item) in report.unverified_items.iter().enumerate() {
            let _ = write!(out, "    {}", json_quote(item));
            if idx + 1 < report.unverified_items.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ],\n");
    } else {
        out.push_str("],\n");
    }

    out.push_str("  \"warnings\": [");
    if !report.warnings.is_empty() {
        out.push('\n');
        for (idx, w) in report.warnings.iter().enumerate() {
            let _ = write!(out, "    {}", json_quote(w));
            if idx + 1 < report.warnings.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ]\n");
    } else {
        out.push_str("]\n");
    }

    out.push_str("}\n");
    out
}

fn write_evaluations_json(out: &mut String, evals: &[TargetEvaluation]) {
    out.push('[');
    if !evals.is_empty() {
        out.push('\n');
        for (idx, ev) in evals.iter().enumerate() {
            out.push_str("      {\n");
            let _ = writeln!(out, "        \"metric\": {},", json_quote(&ev.metric));
            let _ = writeln!(out, "        \"target\": {},", json_quote(&ev.target));
            let _ = writeln!(out, "        \"observed\": {},", json_quote(&ev.observed));
            let _ = writeln!(
                out,
                "        \"status\": {},",
                json_quote(target_status_str(ev.status))
            );
            let _ = writeln!(out, "        \"notes\": {}", json_quote(&ev.notes));
            out.push_str("      }");
            if idx + 1 < evals.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("    ]");
    } else {
        out.push(']');
    }
}

fn target_status_str(status: TargetCheckStatus) -> &'static str {
    match status {
        TargetCheckStatus::Pass => "PASS",
        TargetCheckStatus::Fail => "FAIL",
        TargetCheckStatus::Unverified => "UNVERIFIED",
    }
}

fn pass_fail_label(ok: bool) -> &'static str {
    if ok {
        "PASS"
    } else {
        "FAIL"
    }
}

fn m6_full_offer() -> NegotiationOffer {
    NegotiationOffer {
        min_version: ProtocolVersion::CURRENT,
        max_version: ProtocolVersion::CURRENT,
        features: FeatureFlags::VIDEO_H264
            .union(FeatureFlags::KEYFRAME_REQUEST)
            .union(FeatureFlags::DIAGNOSTICS)
            .union(FeatureFlags::INPUT_CONTROL)
            .union(FeatureFlags::CLIPBOARD_TEXT),
        codecs: vec![Codec::H264],
        app_version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

fn authorize_with_trust_store(
    store: &FileTrustStore,
    peer_fp: Option<CertificateFingerprint>,
    client_offer: &NegotiationOffer,
) -> Result<FeatureFlags, String> {
    let Some(cert_fp) = peer_fp else {
        return Err("client did not present a mutual-TLS device certificate".to_string());
    };
    let dev_fp = DeviceFingerprint::parse_hex(&cert_fp.to_hex_colon())
        .map_err(|err| format!("invalid client certificate fingerprint: {err}"))?;
    let authorized = store
        .authorize_connection(&dev_fp, client_offer.features)
        .map_err(|err| err.to_string())?;
    Ok(authorized.effective_features)
}

fn resolve_effective_config_dir(explicit: Option<&Path>) -> Result<PathBuf, M2Error> {
    match explicit {
        Some(path) => Ok(path.to_path_buf()),
        None => default_config_dir().map_err(M2Error::from),
    }
}

fn derive_device_id_from_fp(fp: &DeviceFingerprint) -> String {
    let hex = fp.to_hex_plain();
    format!("qm-{}", &hex[..16])
}

fn parse_device_socket_addr(raw: &str) -> Result<SocketAddr, M2Error> {
    if let Ok(addr) = raw.parse::<SocketAddr>() {
        return Ok(addr);
    }
    if let Ok(ip) = raw.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, DEFAULT_QUICKMOTE_PORT));
    }
    Err(M2Error::Cli(format!(
        "invalid stored device address `{raw}` (expected ip:port or ip)"
    )))
}

fn is_retryable_connect_error(err: &TransportError) -> bool {
    matches!(
        err,
        TransportError::QuicConnect(_)
            | TransportError::QuicConnection(_)
            | TransportError::Io(_)
            | TransportError::SessionEnded(_)
    )
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn next_record_id() -> String {
    static RECORD_COUNTER: AtomicU64 = AtomicU64::new(1);
    let seq = RECORD_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("sess-{}-{}-{seq}", std::process::id(), unix_now_secs())
}

fn render_device_mutation(action: &str, device: &PairedDevice, format: OutputFormat) -> String {
    match format {
        OutputFormat::Json => {
            let mut out = String::new();
            out.push_str("{\n");
            let _ = writeln!(out, "  \"schema_version\": {SCHEMA_VERSION},");
            out.push_str("  \"command\": \"devices\",\n");
            let _ = writeln!(out, "  \"action\": {},", json_quote(action));
            out.push_str("  \"device\": {\n");
            let _ = writeln!(out, "    \"device_id\": {},", json_quote(&device.device_id));
            let _ = writeln!(out, "    \"name\": {},", json_quote(&device.name));
            let _ = writeln!(
                out,
                "    \"fingerprint\": {},",
                json_quote(&device.fingerprint.to_hex_colon())
            );
            match device.address.as_deref() {
                Some(addr) => {
                    let _ = writeln!(out, "    \"address\": {},", json_quote_raw(addr));
                }
                None => out.push_str("    \"address\": null,\n"),
            }
            let _ = writeln!(out, "    \"favorite\": {},", device.favorite);
            let _ = writeln!(
                out,
                "    \"permissions\": {},",
                json_quote(&device.permissions.to_string())
            );
            let _ = writeln!(out, "    \"revoked\": {}", device.revoked);
            out.push_str("  }\n");
            out.push_str("}\n");
            out
        }
        OutputFormat::Text => {
            format!(
                "Device {} ({}) updated [action={}, favorite={}, perms={}, revoked={}]\n",
                sanitize_text(&device.name),
                sanitize_text(&device.device_id),
                action,
                device.favorite,
                device.permissions,
                device.revoked
            )
        }
    }
}

fn probe_tailscale_peers() -> Result<Vec<TailscalePeer>, &'static str> {
    let candidates: &[&str] = if cfg!(target_os = "macos") {
        &["tailscale", MACOS_TAILSCALE_APP_CLI]
    } else {
        &["tailscale"]
    };
    let mut failure = "not_installed";
    for bin in candidates {
        let mut cmd = Command::new(bin);
        cmd.env("TAILSCALE_BE_CLI", "1").args(["status", "--json"]);
        let output = match run_command_with_timeout(&mut cmd, TAILSCALE_CLI_PROBE_TIMEOUT) {
            Ok(output) => output,
            Err(err) => {
                if err.kind() != std::io::ErrorKind::NotFound {
                    failure = "unavailable";
                }
                continue;
            }
        };
        failure = "unavailable";
        let Ok(stdout) = String::from_utf8(output.stdout) else {
            continue;
        };
        let Ok(root) = parse_json(&stdout) else {
            continue;
        };
        match root.get("BackendState").and_then(|state| state.as_str()) {
            Some("NeedsMachineAuth") => return Err("needs_approval"),
            Some("NeedsLogin") => return Err("needs_login"),
            Some("Stopped") => return Err("stopped"),
            Some("Running") if output.status.success() => {
                return parse_tailscale_status_json(&stdout).map_err(|_| "unavailable");
            }
            _ => continue,
        }
    }
    Err(failure)
}

fn probe_tailscale_reachability() -> TailscaleReachability {
    match probe_tailscale_peers() {
        Ok(peers) => {
            let peer_count = peers.len();
            let online_peers = peers.iter().filter(|p| p.online).count();
            let direct_peers = peers.iter().filter(|p| p.direct_path == Some(true)).count();
            let relayed_peers = peers
                .iter()
                .filter(|p| p.direct_path == Some(false))
                .count();
            TailscaleReachability {
                available: true,
                status: "available".to_string(),
                peer_count,
                online_peers,
                direct_peers,
                relayed_peers,
            }
        }
        Err(reason) => TailscaleReachability {
            available: false,
            status: reason.to_string(),
            peer_count: 0,
            online_peers: 0,
            direct_peers: 0,
            relayed_peers: 0,
        },
    }
}

fn probe_encoder_capabilities() -> Vec<String> {
    let mut caps = Vec::new();
    #[cfg(target_os = "macos")]
    {
        caps.push("videotoolbox-h264-inproc".to_string());
        caps.push("videotoolbox-hevc-inproc".to_string());
    }
    let probed = probe_ffmpeg_encoders();
    for kind in probed.available_backends {
        let label = kind.as_str().to_string();
        if !caps.contains(&label) {
            caps.push(label);
        }
    }
    if caps.is_empty() {
        caps.push("fake".to_string());
    }
    caps
}

/// Combines probed FFmpeg hardware accelerators and Linux GStreamer hardware decoder labels into
/// a deduplicated diagnostics capability list, filtering out [`DecoderBackendKind::Fake`] and
/// always retaining `"software-h264"` as the universal fallback.
#[must_use]
pub fn collect_decoder_capabilities_from_probes(
    is_macos: bool,
    ffmpeg_hwaccels: &[DecoderBackendKind],
    gst_hw_decoders: &[String],
) -> Vec<String> {
    let mut caps = Vec::new();
    if is_macos {
        caps.push("videotoolbox-inproc".to_string());
    }
    for kind in ffmpeg_hwaccels {
        if *kind == DecoderBackendKind::Fake {
            continue;
        }
        let label = kind.as_str().to_string();
        if !caps.contains(&label) {
            caps.push(label);
        }
    }
    for label in gst_hw_decoders {
        if !label.is_empty() && !caps.contains(label) {
            caps.push(label.clone());
        }
    }
    if !caps.iter().any(|c| c == "software-h264") {
        caps.push("software-h264".to_string());
    }
    caps
}

/// Probes available local video decoder capabilities for `diagnostics` output, combining FFmpeg
/// hardware accelerators, macOS in-process VideoToolbox, Linux GStreamer hardware decoders, and
/// the software H.264 fallback.
#[must_use]
pub fn probe_decoder_capabilities() -> Vec<String> {
    let ffmpeg_hwaccels = probe_ffmpeg_hwaccels();
    #[cfg(target_os = "linux")]
    let gst_hw_decoders = crate::sink::probe_linux_gst_hw_decoders();
    #[cfg(not(target_os = "linux"))]
    let gst_hw_decoders: Vec<String> = Vec::new();

    collect_decoder_capabilities_from_probes(
        cfg!(target_os = "macos"),
        &ffmpeg_hwaccels,
        &gst_hw_decoders,
    )
}

fn measure_current_binary_size_mb() -> Result<f64, M2Error> {
    let exe = std::env::current_exe()?;
    measure_file_size_mb(&exe).map_err(M2Error::from)
}

fn fmt_f64(value: f64) -> String {
    if value.is_finite() {
        format!("{value:.3}")
    } else {
        "0.000".to_string()
    }
}

fn read_pairing_code() -> Result<PairingCode, M2Error> {
    use std::io::{BufRead, Read};
    let mut line = String::new();
    std::io::stdin().lock().take(32).read_line(&mut line)?;
    Ok(PairingCode::parse(line.trim())?)
}

/// File-backed store for pending host pairing challenges (`0600` permissions on Unix).
struct PendingPairingStore {
    // The data file is atomically replaced, so lock a stable sibling for the whole transaction.
    _lock: fs::File,
    path: PathBuf,
    challenges: Vec<PairingChallenge>,
}

impl PendingPairingStore {
    fn open(path: impl Into<PathBuf>) -> Result<Self, M2Error> {
        let path = path.into();
        let mut options = fs::OpenOptions::new();
        options.create(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lock = options.open(path.with_extension("lock"))?;
        lock.lock()?;
        let mut challenges = Vec::new();
        if path.exists() {
            let raw = fs::read_to_string(&path)?;
            challenges = parse_pending_pairings_json(&raw)?;
        }
        Ok(Self {
            path,
            challenges,
            _lock: lock,
        })
    }

    fn insert(&mut self, challenge: PairingChallenge) -> Result<(), M2Error> {
        // Redemption is scoped to the host profile, independent of address or port.
        self.challenges.clear();
        self.challenges.push(challenge);
        self.persist()
    }

    fn approve(&mut self, code: PairingCode) -> Result<(), M2Error> {
        let entry = self
            .challenges
            .iter_mut()
            .find(|c| c.code == code && c.approval_required && !c.is_expired(unix_now_secs()))
            .ok_or_else(|| M2Error::Cli("no matching unexpired draft invitation".into()))?;
        entry.approval_required = false;
        entry.consumed = false;
        self.persist()
    }

    fn redeem(&mut self, raw_code: &str, now_secs: u64) -> Result<PairingChallenge, M2Error> {
        let normalized = PairingCode::parse(raw_code)?;
        let Some(challenge) = self.challenges.iter_mut().find(|c| c.code == normalized) else {
            return Err(M2Error::Mvp(quickmote_core::MvpError::Pairing(
                "unknown pairing code".to_string(),
            )));
        };
        if challenge.consumed || challenge.approval_required {
            return Err(M2Error::Mvp(quickmote_core::MvpError::Pairing(
                "pairing code has already been used".to_string(),
            )));
        }
        if challenge.is_expired(now_secs) {
            return Err(M2Error::Mvp(quickmote_core::MvpError::Pairing(
                "pairing code has expired".to_string(),
            )));
        }
        challenge.consumed = true;
        let redeemed = challenge.clone();
        self.persist()?;
        Ok(redeemed)
    }

    fn persist(&self) -> Result<(), M2Error> {
        let json = serialize_pending_pairings_json(&self.challenges);
        write_secure_file(&self.path, json.as_bytes())
    }
}

fn serialize_pending_pairings_json(challenges: &[PairingChallenge]) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    let _ = writeln!(out, "  \"schema_version\": {SCHEMA_VERSION},");
    out.push_str("  \"challenges\": [");
    if !challenges.is_empty() {
        out.push('\n');
        for (idx, c) in challenges.iter().enumerate() {
            out.push_str("    {\n");
            let _ = writeln!(out, "      \"code\": {},", json_quote_raw(c.code.as_str()));
            let _ = writeln!(
                out,
                "      \"host_device_id\": {},",
                json_quote_raw(&c.host_device_id)
            );
            let _ = writeln!(
                out,
                "      \"host_name\": {},",
                json_quote_raw(&c.host_name)
            );
            let _ = writeln!(
                out,
                "      \"host_fingerprint\": {},",
                json_quote_raw(&c.host_fingerprint.to_hex_colon())
            );
            let _ = writeln!(
                out,
                "      \"host_addr\": {},",
                json_quote_raw(&c.host_addr)
            );
            let _ = writeln!(out, "      \"created_at_secs\": {},", c.created_at_secs);
            let _ = writeln!(out, "      \"expires_at_secs\": {},", c.expires_at_secs);
            let _ = writeln!(out, "      \"approval_required\": {},", c.approval_required);
            let _ = writeln!(out, "      \"consumed\": {}", c.consumed);
            out.push_str("    }");
            if idx + 1 < challenges.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ]\n");
    } else {
        out.push_str("]\n");
    }
    out.push_str("}\n");
    out
}

fn parse_pending_pairings_json(raw: &str) -> Result<Vec<PairingChallenge>, M2Error> {
    let root = parse_json(raw)
        .map_err(|err| M2Error::Cli(format!("invalid pending-pairings JSON: {err}")))?;
    let arr = root
        .get("challenges")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| M2Error::Cli("pending-pairings JSON missing `challenges`".to_string()))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let code_str = req_str(item, "code")?;
        let code = PairingCode::parse(&code_str)?;
        let host_device_id = req_str(item, "host_device_id")?;
        let host_name = req_str(item, "host_name")?;
        let fp_str = req_str(item, "host_fingerprint")?;
        let host_fingerprint = DeviceFingerprint::parse_hex(&fp_str)?;
        let host_addr = req_str(item, "host_addr")?;
        let created_at_secs = req_u64(item, "created_at_secs")?;
        let expires_at_secs = req_u64(item, "expires_at_secs")?;
        let consumed = item
            .get("consumed")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        out.push(PairingChallenge {
            approval_required: item
                .get("approval_required")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
            code,
            host_device_id,
            host_name,
            host_fingerprint,
            host_addr,
            created_at_secs,
            expires_at_secs,
            consumed,
        });
    }
    Ok(out)
}

fn serialize_sessions_json(sessions: &[ActiveSessionRecord]) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    let _ = writeln!(out, "  \"schema_version\": {SCHEMA_VERSION},");
    out.push_str("  \"sessions\": [");
    if !sessions.is_empty() {
        out.push('\n');
        for (idx, s) in sessions.iter().enumerate() {
            out.push_str("    {\n");
            let _ = writeln!(
                out,
                "      \"session_id\": {},",
                json_quote_raw(&s.record_id)
            );
            let _ = writeln!(out, "      \"target\": {},", json_quote_raw(&s.target));
            match s.device_id.as_deref() {
                Some(id) => {
                    let _ = writeln!(out, "      \"device_id\": {},", json_quote_raw(id));
                }
                None => out.push_str("      \"device_id\": null,\n"),
            }
            let _ = writeln!(out, "      \"address\": {},", json_quote_raw(&s.address));
            let _ = writeln!(out, "      \"started_at_secs\": {},", s.started_at_secs);
            let _ = writeln!(out, "      \"pid\": {}", s.pid);
            out.push_str("    }");
            if idx + 1 < sessions.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ]\n");
    } else {
        out.push_str("]\n");
    }
    out.push_str("}\n");
    out
}

fn parse_sessions_json(raw: &str) -> Result<Vec<ActiveSessionRecord>, M2Error> {
    let root =
        parse_json(raw).map_err(|err| M2Error::Cli(format!("invalid sessions JSON: {err}")))?;
    let arr = root
        .get("sessions")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| M2Error::Cli("sessions JSON missing `sessions`".to_string()))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let record_id = req_str(item, "session_id")?;
        let target = req_str(item, "target")?;
        let device_id = match item.get("device_id") {
            None | Some(JsonValue::Null) => None,
            Some(JsonValue::String(s)) => Some(s.clone()),
            Some(_) => {
                return Err(M2Error::Cli(
                    "sessions JSON `device_id` must be string or null".to_string(),
                ));
            }
        };
        let address = req_str(item, "address")?;
        let started_at_secs = req_u64(item, "started_at_secs")?;
        let pid = u32::try_from(req_u64(item, "pid")?).unwrap_or(0);
        out.push(ActiveSessionRecord {
            record_id,
            target,
            device_id,
            address,
            started_at_secs,
            pid,
        });
    }
    Ok(out)
}

fn req_str(obj: &JsonValue, key: &str) -> Result<String, M2Error> {
    obj.get(key)
        .and_then(JsonValue::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| M2Error::Cli(format!("JSON object missing string `{key}`")))
}

fn req_u64(obj: &JsonValue, key: &str) -> Result<u64, M2Error> {
    match obj.get(key) {
        Some(JsonValue::Number(raw)) => raw
            .parse::<u64>()
            .map_err(|_| M2Error::Cli(format!("JSON field `{key}` is not a valid u64"))),
        _ => Err(M2Error::Cli(format!("JSON object missing integer `{key}`"))),
    }
}

fn json_quote_raw(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn write_secure_file(target: &Path, bytes: &[u8]) -> Result<(), M2Error> {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let parent = target
        .parent()
        .ok_or_else(|| M2Error::Cli("target file has no parent directory".to_string()))?;
    fs::create_dir_all(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    }

    let name = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("qm-state");
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.tmp.{}.{seq}", std::process::id()));

    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    let write_res = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, target)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_res?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn run_command_with_timeout_kills_and_reaps_hanging_child() {
        let start = Instant::now();
        let mut sleep_cmd = Command::new("/bin/sleep");
        sleep_cmd.arg("30");
        let err = run_command_with_timeout(&mut sleep_cmd, Duration::from_millis(150))
            .expect_err("hanging /bin/sleep must time out");
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "timeout returned too slowly: {:?}",
            start.elapsed()
        );

        // Also record the exact child PID via `exec /bin/sleep 30` so we can verify it is both
        // dead and reaped (`kill -0` returns ESRCH, not alive/zombie).
        let pid_file =
            std::env::temp_dir().join(format!("quickmote-timeout-test-{}.pid", std::process::id()));
        let _ = fs::remove_file(&pid_file);

        let start_pid = Instant::now();
        let mut tracked_cmd = Command::new("/bin/sh");
        tracked_cmd
            .args(["-c", "echo $$ > \"$1\"; exec /bin/sleep 30", "_"])
            .arg(&pid_file);
        let tracked_err = run_command_with_timeout(&mut tracked_cmd, Duration::from_millis(250))
            .expect_err("tracked hanging sleep must time out");
        assert_eq!(tracked_err.kind(), std::io::ErrorKind::TimedOut);
        assert!(
            start_pid.elapsed() < Duration::from_secs(1),
            "tracked timeout returned too slowly: {:?}",
            start_pid.elapsed()
        );

        let raw_pid = fs::read_to_string(&pid_file).expect("child PID file must be written");
        let _ = fs::remove_file(&pid_file);
        let child_pid: u32 = raw_pid.trim().parse().expect("valid child PID");
        assert!(
            !is_process_alive(child_pid),
            "timed-out child PID {child_pid} must be killed and reaped"
        );

        // Verify non-exec wrapper scripts (like macOS `/usr/local/bin/tailscale`) also have
        // their grandchildren terminated via process-group SIGKILL so pipes close immediately.
        let grand_pid_file = std::env::temp_dir().join(format!(
            "quickmote-timeout-grandchild-{}.pid",
            std::process::id()
        ));
        let _ = fs::remove_file(&grand_pid_file);
        let start_grand = Instant::now();
        let mut wrapper_cmd = Command::new("/bin/sh");
        wrapper_cmd
            .args(["-c", "/bin/sleep 30 & echo $! > \"$1\"; wait", "_"])
            .arg(&grand_pid_file);
        let wrapper_err = run_command_with_timeout(&mut wrapper_cmd, Duration::from_millis(250))
            .expect_err("wrapper with hanging grandchild must time out");
        assert_eq!(wrapper_err.kind(), std::io::ErrorKind::TimedOut);
        assert!(
            start_grand.elapsed() < Duration::from_secs(1),
            "wrapper timeout hung waiting for grandchild pipes: {:?}",
            start_grand.elapsed()
        );
        let raw_grand_pid =
            fs::read_to_string(&grand_pid_file).expect("grandchild PID file must be written");
        let _ = fs::remove_file(&grand_pid_file);
        let grand_pid: u32 = raw_grand_pid.trim().parse().expect("valid grandchild PID");
        std::thread::sleep(Duration::from_millis(30));
        assert!(
            !is_process_alive(grand_pid),
            "timed-out grandchild PID {grand_pid} must be killed via process group"
        );

        // Verify fast normal commands still capture stdout cleanly.
        let mut ok_cmd = Command::new("/bin/echo");
        ok_cmd.arg("quickmote-ok");
        let out = run_command_with_timeout(&mut ok_cmd, Duration::from_secs(2))
            .expect("echo must succeed");
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "quickmote-ok");
    }
}
