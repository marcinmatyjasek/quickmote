//! Seamless Apps (`apps`) and v2 Access Policy (`access`) CLI orchestration.
//!
//! All app discovery and lock-state probes run lazily on demand when invoked, introducing zero
//! background overhead when Seamless Apps is unused.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use quickmote_apps::admin_sync::{
    GuestBoundaryEnforcer, GuestSharingDecision, LiveRevocationCoordinator, RevocationAction,
    RevocationScope,
};
use quickmote_apps::catalog::{
    is_quickmote_self_app, AppCatalog, AppEntry, CatalogQuery, LaunchDecision, LaunchDedupeKey,
    LaunchPolicyResolver, LaunchResolver, MultiMatchPreference,
};
use quickmote_apps::contracts::{
    CapabilitySupport, HostCapabilityMatrix, HostOsFamily, OsVersion, SessionOwnershipMode,
};
use quickmote_apps::unattended_peripherals::{HostLockState, HostLockStateMonitor};
use quickmote_apps::workspaces::{WorkspaceDefinition, WorkspaceLaunchIntent, WorkspaceStore};
use quickmote_core::{
    default_config_dir, load_existing_identity, load_or_create_identity, AccessCapabilities,
    AccessCapability, AuthorizedSessionV2, DeviceCollectionKind, DeviceFingerprint,
    DevicePermissions, FileAccessPolicyStore, FileTrustStore, GrantDuration, MvpError,
    PeerAccessPolicy, PermissionPreset, RequestedSessionKind, Role, StorageMode, TrustStore,
};
use quickmote_media::{Codec, VideoDimensions};
use quickmote_probe::sanitize::{json_quote, parse_json, sanitize_text, JsonValue};
use quickmote_protocol::{
    ControlMessage, FeatureFlags, FrameReassemblerConfig, ProtocolVersion, StreamPreamble, TlvField,
};
use quickmote_transport::{
    accept_prefixed_uni_stream, ClientConnectConfig, ClientVideoSession, EphemeralIdentity,
    NetworkPolicy, TransportError, TransportTimeouts, TrustPolicy, DEFAULT_MAX_IDLE_TIMEOUT,
};
use tokio::sync::watch;

use crate::cli::{
    AccessAction, AccessCheckKind, AccessCliConfig, AppsAction, AppsCliConfig,
    AppsLaunchPolicyChoice, ClientCliConfig, DecoderChoice, OutputFormat, RenderSinkChoice,
};
use crate::error::M2Error;
use crate::format::{render_m2_report_json, render_m2_report_text};

/// File name for persisted v2 access policies inside Quickmote's config directory.
pub const ACCESS_POLICY_FILE: &str = "access-policy.json";

/// File name for the monotonic live revocation / policy-generation cutoff marker.
pub const POLICY_GENERATION_FILE: &str = "policy-generation";

/// File name for persisted portable workspace definitions.
pub const WORKSPACES_FILE: &str = "workspaces.json";

/// v1.1 `AppsEnvelope` TLV tag: client requests the host's application catalog
/// (value: optional UTF-8 search query).
pub const TLV_APPS_REQ_CATALOG: u16 = 0x0101;

/// v1.1 `AppsEnvelope` TLV tag: client requests the host's live windows list (empty value).
pub const TLV_APPS_REQ_WINDOWS: u16 = 0x0102;

/// v1.1 `AppsEnvelope` TLV tag: client requests launching/attaching an application
/// (value: UTF-8 JSON `{"app_id":"...","project_id":null,"policy":"...","stream":true|false}`).
pub const TLV_APPS_REQ_LAUNCH: u16 = 0x0103;

/// Session-local app viewport, two big-endian u16 dimensions in logical pixels.
pub(crate) const TLV_APPS_REQ_RESIZE: u16 = 0x0104;

/// Explicit Seamless App window close (`X` button) requesting graceful termination of a
/// remotely launched host application when safe (empty value).
pub(crate) const TLV_APPS_REQ_CLOSE: u16 = 0x0105;

pub(crate) fn resize_request(width: u16, height: u16) -> TlvField {
    TlvField {
        tag: TLV_APPS_REQ_RESIZE,
        flags: 0,
        value: [width.to_be_bytes(), height.to_be_bytes()].concat(),
    }
}

pub(crate) fn close_app_request() -> TlvField {
    TlvField {
        tag: TLV_APPS_REQ_CLOSE,
        flags: 0,
        value: Vec::new(),
    }
}

pub(crate) fn is_close_app_request(field: &TlvField) -> bool {
    field.tag == TLV_APPS_REQ_CLOSE && field.flags == 0
}

pub(crate) fn parse_resize_request(field: &TlvField) -> Option<(u32, u32)> {
    use quickmote_capture::linux_isolated::MAX_KIOSK_VIEWPORT;
    if field.tag != TLV_APPS_REQ_RESIZE || field.flags != 0 {
        return None;
    }
    let &[a, b, c, d] = field.value.as_slice() else {
        return None;
    };
    let w = u32::from(u16::from_be_bytes([a, b]));
    let h = u32::from(u16::from_be_bytes([c, d]));
    if w == 0 || h == 0 {
        return None;
    }
    // Fit oversized windows proportionally, then align to the encoder's 4:2:0 grid.
    let scale = (f64::from(MAX_KIOSK_VIEWPORT.0) / f64::from(w))
        .min(f64::from(MAX_KIOSK_VIEWPORT.1) / f64::from(h))
        .min(1.0);
    let even = |n: u32| ((f64::from(n) * scale).round() as u32) & !1;
    Some((even(w).max(360), even(h).max(180)))
}

/// v1.1 `AppsEnvelope` TLV tag: host reports an application-layer Seamless Apps error
/// (value: UTF-8 error message).
pub const TLV_APPS_RESP_ERROR: u16 = 0x02FF;

const TRUST_STORE_FILE: &str = "trust-store.json";
const SCHEMA_VERSION: u32 = 1;
const MAX_REMOTE_APPS_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const REMOTE_APPS_RESPONSE_TIMEOUT: Duration = Duration::from_secs(15);
const REMOTE_APPS_V1_0_HOST_ERROR: &str =
    "Remote host does not support Seamless Apps (protocol v1.0). Update Quickmote on the host.";
const LEGACY_PEER_APPS_DENIED_ERROR: &str = "Apps access is not enabled for this device on the host yet. Open Permissions on the host and choose My Devices or Apps Only.";

/// Executes a parsed `quickmote-cli apps ...` subcommand and returns the rendered text or JSON.
///
/// # Errors
///
/// Returns [`M2Error`] if arguments fail security validation, access policy denies the request,
/// or config-directory I/O fails.
pub fn run_apps_cli(config: &AppsCliConfig) -> Result<String, M2Error> {
    match &config.action {
        AppsAction::Capabilities => {
            let matrix = detect_host_capability_matrix();
            Ok(render_capabilities(&matrix, config.output_format))
        }
        AppsAction::LockState => {
            let state = detect_live_host_lock_state();
            Ok(render_lock_state(state, config.output_format))
        }
        AppsAction::Workspaces => {
            let dir = resolve_effective_config_dir(config.config_dir.as_deref())?;
            let store = load_workspace_store(&dir.join(WORKSPACES_FILE))?;
            Ok(render_workspaces(&store, config.output_format))
        }
        AppsAction::Catalog {
            target,
            search,
            include_running,
            allow_loopback: _,
        } => run_apps_catalog(
            target.as_deref(),
            search.as_deref(),
            *include_running,
            config.config_dir.as_deref(),
            config.output_format,
        ),
        AppsAction::Windows {
            target,
            allow_loopback: _,
        } => run_apps_windows(
            target.as_deref(),
            config.config_dir.as_deref(),
            config.output_format,
        ),
        AppsAction::Launch {
            target,
            app_id,
            render,
            viewer_bin: _,
            lang,
            input_mode,
            project_id,
            policy,
            allow_loopback,
            portable,
        } => run_apps_launch(
            target,
            app_id,
            *render,
            *lang,
            *input_mode,
            project_id.as_deref(),
            *policy,
            *allow_loopback,
            *portable,
            config.config_dir.as_deref(),
            config.output_format,
        ),
    }
}

/// Executes a parsed `quickmote-cli access ...` subcommand and returns the rendered text or JSON.
///
/// # Errors
///
/// Returns [`M2Error`] if the target device/person is unknown, arguments are invalid, or
/// persistent trust/policy store I/O fails.
pub fn run_access_cli(config: &AccessCliConfig) -> Result<String, M2Error> {
    let dir = resolve_effective_config_dir(config.config_dir.as_deref())?;
    let trust_path = dir.join(TRUST_STORE_FILE);
    let policy_path = dir.join(ACCESS_POLICY_FILE);

    match &config.action {
        AccessAction::List { device_id } => {
            let trust = FileTrustStore::open(&trust_path)?;
            let policy_store = FileAccessPolicyStore::open(&policy_path)?;
            let generation = read_policy_generation(&dir);
            Ok(render_access_list(
                &trust,
                &policy_store,
                device_id.as_deref(),
                generation,
                config.output_format,
            ))
        }
        AccessAction::SetPreset {
            device_id,
            preset,
            allowed_app_ids,
            role,
        } => {
            let mut trust = FileTrustStore::open(&trust_path)?;
            let mut policy_store = FileAccessPolicyStore::open(&policy_path)?;

            if trust.get_by_id(device_id).is_none() {
                return Err(M2Error::Mvp(MvpError::Unauthorized(format!(
                    "unknown paired device `{device_id}`"
                ))));
            }

            let existing = policy_store.get_policy(device_id).cloned();
            let effective_role = role.unwrap_or_else(|| {
                existing
                    .as_ref()
                    .map(|p| p.role)
                    .unwrap_or_else(|| default_role_for_preset(*preset))
            });
            let collection = existing
                .as_ref()
                .map(|p| p.collection)
                .unwrap_or_else(|| default_collection_for_preset(*preset));
            let person_id = existing.as_ref().and_then(|p| p.person_id.clone());
            let shared_folders = existing
                .as_ref()
                .map(|p| p.shared_folders.clone())
                .unwrap_or_default();
            let duration = existing
                .as_ref()
                .map(|p| p.duration)
                .unwrap_or(GrantDuration::Permanent);

            let mut cleaned_apps = Vec::new();
            for app in allowed_app_ids {
                let trimmed = app.trim();
                if !trimmed.is_empty() {
                    validate_launch_arguments(trimmed, None)?;
                    if !cleaned_apps.iter().any(|item| item == trimmed) {
                        cleaned_apps.push(trimmed.to_string());
                    }
                }
            }

            let policy = PeerAccessPolicy {
                device_id: device_id.clone(),
                person_id,
                role: effective_role,
                preset: *preset,
                collection,
                capabilities: preset.default_capabilities(),
                allowed_app_ids: cleaned_apps,
                shared_folders,
                duration,
                blocked: false,
                revoked: false,
            };

            let legacy_perms = policy.legacy_trust_permissions();
            policy_store.upsert_policy(policy.clone())?;
            trust.set_permissions(device_id, legacy_perms)?;

            let generation = bump_policy_generation(
                &dir,
                RevocationAction::Disconnect,
                &RevocationScope::SingleDevice {
                    device_id: device_id.clone(),
                },
            )?;

            Ok(render_policy_mutation(
                "set-preset",
                &policy,
                legacy_perms,
                generation,
                config.output_format,
            ))
        }
        AccessAction::Check {
            device_id,
            kind,
            app_id,
        } => {
            let trust = FileTrustStore::open(&trust_path)?;
            let policy_store = FileAccessPolicyStore::open(&policy_path)?;
            let result = evaluate_device_access_check(
                &trust,
                &policy_store,
                device_id,
                *kind,
                app_id.as_deref(),
            );
            Ok(render_access_check(
                device_id,
                *kind,
                app_id.as_deref(),
                &result,
                config.output_format,
            ))
        }
        AccessAction::Block { device_id } => {
            let mut trust = FileTrustStore::open(&trust_path)?;
            let mut policy_store = FileAccessPolicyStore::open(&policy_path)?;

            let updated = if policy_store.get_policy(device_id).is_some() {
                policy_store.block_device(device_id, true)?
            } else if trust.get_by_id(device_id).is_some() {
                let policy = PeerAccessPolicy {
                    device_id: device_id.clone(),
                    person_id: None,
                    role: Role::User,
                    preset: PermissionPreset::Custom,
                    collection: DeviceCollectionKind::MyDevices,
                    capabilities: AccessCapabilities::empty(),
                    allowed_app_ids: Vec::new(),
                    shared_folders: Vec::new(),
                    duration: GrantDuration::Permanent,
                    blocked: true,
                    revoked: false,
                };
                policy_store.upsert_policy(policy.clone())?;
                policy
            } else {
                return Err(M2Error::Mvp(MvpError::Unauthorized(format!(
                    "unknown device `{device_id}`"
                ))));
            };

            let legacy_perms = updated.legacy_trust_permissions();
            if trust.get_by_id(device_id).is_some() {
                let _ = trust.set_permissions(device_id, legacy_perms);
            }

            let generation = bump_policy_generation(
                &dir,
                RevocationAction::Block,
                &RevocationScope::SingleDevice {
                    device_id: device_id.clone(),
                },
            )?;

            Ok(render_policy_mutation(
                "block",
                &updated,
                legacy_perms,
                generation,
                config.output_format,
            ))
        }
        AccessAction::Unpair { device_id } => {
            let mut trust = FileTrustStore::open(&trust_path)?;
            let mut policy_store = FileAccessPolicyStore::open(&policy_path)?;

            if trust.get_by_id(device_id).is_none() && policy_store.get_policy(device_id).is_none()
            {
                return Err(M2Error::Mvp(MvpError::Unauthorized(format!(
                    "unknown device `{device_id}`"
                ))));
            }

            policy_store.unpair_device(device_id, &mut trust)?;
            let generation = bump_policy_generation(
                &dir,
                RevocationAction::Unpair,
                &RevocationScope::SingleDevice {
                    device_id: device_id.clone(),
                },
            )?;

            Ok(render_revocation_summary(
                "unpair",
                device_id,
                std::slice::from_ref(device_id),
                generation,
                config.output_format,
            ))
        }
        AccessAction::RevokePerson { person_id } => {
            let mut trust = FileTrustStore::open(&trust_path)?;
            let mut policy_store = FileAccessPolicyStore::open(&policy_path)?;
            let revoked_devices = policy_store.revoke_person(person_id)?;
            for dev_id in &revoked_devices {
                if trust.get_by_id(dev_id).is_some() {
                    let _ = trust.set_permissions(dev_id, DevicePermissions::empty());
                    let _ = trust.revoke(dev_id);
                }
            }
            let generation = bump_policy_generation(
                &dir,
                RevocationAction::Unpair,
                &RevocationScope::PersonWide {
                    owner_id: person_id.clone(),
                },
            )?;

            Ok(render_revocation_summary(
                "revoke-person",
                person_id,
                &revoked_devices,
                generation,
                config.output_format,
            ))
        }
    }
}

/// Parses a macOS `sw_vers -productVersion` string (e.g. `"14.2.1"` or `"13.6"`) into [`OsVersion`].
#[must_use]
pub fn parse_macos_product_version(raw: &str) -> Option<OsVersion> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut parts = trimmed.split('.');
    let major = parts.next()?.trim().parse::<u32>().ok()?;
    let minor = parts
        .next()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0);
    let patch = parts
        .next()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0);
    Some(OsVersion::new(major, minor, patch))
}

/// Builds the [`HostCapabilityMatrix`] for a macOS host at `version`, preserving exact patch
/// metadata while applying the macOS 14.2+ Seamless Apps runtime gate.
#[must_use]
pub fn capability_matrix_for_macos_version(version: OsVersion) -> HostCapabilityMatrix {
    let mut matrix = HostCapabilityMatrix::macos(version.major, version.minor);
    matrix.os_version = version;
    matrix
}

const OS_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Detects the runtime [`HostCapabilityMatrix`] for the current host OS.
///
/// On macOS, queries `sw_vers -productVersion` to apply the macOS 14.2+ Seamless Apps runtime
/// gate accurately. On Linux, returns the GNOME/Wayland matrix with detected distro version when
/// available.
#[must_use]
pub fn detect_host_capability_matrix() -> HostCapabilityMatrix {
    if cfg!(target_os = "macos") {
        let mut cmd = Command::new("sw_vers");
        cmd.arg("-productVersion");
        let detected = crate::m6_mvp::run_command_with_timeout(&mut cmd, OS_PROBE_TIMEOUT)
            .ok()
            .filter(|out| out.status.success())
            .and_then(|out| String::from_utf8(out.stdout).ok())
            .and_then(|text| parse_macos_product_version(&text))
            .unwrap_or_else(|| OsVersion::new(14, 2, 0));
        capability_matrix_for_macos_version(detected)
    } else if cfg!(target_os = "linux") {
        let mut matrix = HostCapabilityMatrix::ubuntu_gnome_wayland();
        if let Ok(os_release) = fs::read_to_string("/etc/os-release") {
            if let Some(version) = parse_linux_os_release_version(&os_release) {
                matrix.os_version = version;
            }
        }
        matrix
    } else {
        HostCapabilityMatrix::windows_planned()
    }
}

fn parse_linux_os_release_version(content: &str) -> Option<OsVersion> {
    for line in content.lines() {
        if let Some(rest) = line.trim().strip_prefix("VERSION_ID=") {
            let unquoted = rest.trim().trim_matches('"').trim_matches('\'');
            if let Some(ver) = parse_macos_product_version(unquoted) {
                return Some(ver);
            }
        }
    }
    None
}

/// Normalizes single-line macOS `ioreg -n Root -d1` `IOConsoleUsers` output into newline-delimited
/// `key = value` lines compatible with [`HostLockStateMonitor::parse_macos_cg_session`].
#[must_use]
pub fn normalize_macos_ioreg_console_users(raw: &str) -> String {
    let mut out = String::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if !trimmed.contains("IOConsoleUsers") && !trimmed.contains("CGSSession") {
            continue;
        }
        let body = if let Some((_, rhs)) = trimmed.split_once("IOConsoleUsers") {
            rhs.trim_start_matches(['"', '=', '(', '{', ' ', '\t'])
        } else {
            trimmed
        };
        for token in body.split(',') {
            let cleaned = token.trim_matches([' ', '\t', '(', ')', '{', '}', ';']);
            let Some((k, v)) = cleaned.split_once('=') else {
                continue;
            };
            let key = k.trim().trim_matches('"');
            let val = v.trim().trim_matches('"');
            let mapped_key = if key.eq_ignore_ascii_case("kCGSSessionOnConsoleKey") {
                "kCGSessionOnConsoleKey"
            } else if key.eq_ignore_ascii_case("kCGSessionLoginDoneKey") {
                "kCGSessionLoginWindowDoneKey"
            } else {
                key
            };
            let _ = writeln!(out, "{mapped_key} = {val}");
        }
    }
    out
}

/// Queries the real local operating-system session lock state using [`HostLockStateMonitor`].
///
/// - On macOS, inspects `ioreg -n Root -d1` (`IOConsoleUsers` / `CGSSessionScreenIsLocked`) and
///   parses it through [`HostLockStateMonitor::parse_macos_cg_session`].
/// - On Linux, queries `loginctl show-session` (plus optional GNOME ScreenSaver `GetActive`) and
///   parses it through [`HostLockStateMonitor::parse_linux_session_state`].
#[must_use]
pub fn detect_live_host_lock_state() -> HostLockState {
    if cfg!(target_os = "macos") {
        let mut cmd = Command::new("ioreg");
        cmd.args(["-n", "Root", "-d1"]);
        let Ok(output) = crate::m6_mvp::run_command_with_timeout(&mut cmd, OS_PROBE_TIMEOUT) else {
            return HostLockState::Unknown;
        };
        if !output.status.success() {
            return HostLockState::Unknown;
        }
        let Ok(stdout) = String::from_utf8(output.stdout) else {
            return HostLockState::Unknown;
        };
        let normalized = normalize_macos_ioreg_console_users(&stdout);
        HostLockStateMonitor::parse_macos_cg_session(&normalized)
    } else if cfg!(target_os = "linux") {
        let session_id = std::env::var("XDG_SESSION_ID")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "auto".to_string());
        let mut loginctl_cmd = Command::new("loginctl");
        loginctl_cmd.args([
            "show-session",
            &session_id,
            "-p",
            "LockedHint",
            "-p",
            "Active",
            "-p",
            "State",
        ]);
        let loginctl_out =
            crate::m6_mvp::run_command_with_timeout(&mut loginctl_cmd, OS_PROBE_TIMEOUT)
                .ok()
                .filter(|out| out.status.success())
                .and_then(|out| String::from_utf8(out.stdout).ok())
                .unwrap_or_default();
        let mut gdbus_cmd = Command::new("gdbus");
        gdbus_cmd.args([
            "call",
            "--session",
            "--dest",
            "org.gnome.ScreenSaver",
            "--object-path",
            "/org/gnome/ScreenSaver",
            "--method",
            "org.gnome.ScreenSaver.GetActive",
        ]);
        let gnome_active =
            crate::m6_mvp::run_command_with_timeout(&mut gdbus_cmd, OS_PROBE_TIMEOUT)
                .ok()
                .filter(|out| out.status.success())
                .and_then(|out| String::from_utf8(out.stdout).ok());
        HostLockStateMonitor::parse_linux_session_state(&loginctl_out, gnome_active.as_deref())
    } else {
        HostLockState::Unknown
    }
}

/// Returns the canonical snake_case wire string for [`HostLockState`].
#[must_use]
pub const fn lock_state_as_str(state: HostLockState) -> &'static str {
    match state {
        HostLockState::ActiveUnlocked => "active_unlocked",
        HostLockState::LockedDesktop => "locked_desktop",
        HostLockState::NoSession => "no_session",
        HostLockState::Unknown => "unknown",
        HostLockState::PrebootUnavailable => "preboot_unavailable",
    }
}

/// Reads the current monotonic revocation/policy generation counter from `config_dir`.
///
/// Returns `0` when the marker file does not yet exist or cannot be parsed.
#[must_use]
pub fn read_policy_generation(config_dir: &Path) -> u64 {
    let path = config_dir.join(POLICY_GENERATION_FILE);
    let Ok(raw) = fs::read_to_string(&path) else {
        return 0;
    };
    let trimmed = raw.trim();
    let numeric = trimmed.strip_prefix("cutoff-gen:").unwrap_or(trimmed);
    numeric.trim().parse::<u64>().unwrap_or(0)
}

/// Bumps the live policy/revocation generation marker inside `config_dir` atomically under an
/// advisory lock so any active `host --serve` process observes a strictly monotonic generation
/// bump within `< 100 ms` with zero torn or downgraded reads.
///
/// # Errors
///
/// Returns [`M2Error::Io`] if creating `config_dir` or atomically updating the marker file fails.
pub fn bump_policy_generation(
    config_dir: &Path,
    action: RevocationAction,
    scope: &RevocationScope,
) -> Result<u64, M2Error> {
    fs::create_dir_all(config_dir)?;
    let path = config_dir.join(POLICY_GENERATION_FILE);
    let lock_path = config_dir.join(format!("{POLICY_GENERATION_FILE}.lock"));

    #[cfg(unix)]
    let _lock_file = {
        use std::os::fd::AsRawFd;
        extern "C" {
            fn flock(fd: i32, operation: i32) -> i32;
        }
        const LOCK_EX: i32 = 2;
        let f = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)?;
        loop {
            // SAFETY: valid open file descriptor held for the duration of this function.
            let rc = unsafe { flock(f.as_raw_fd(), LOCK_EX) };
            if rc == 0 {
                break;
            }
            if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return Err(M2Error::Io(std::io::Error::last_os_error()));
            }
        }
        f
    };

    let prev = read_policy_generation(config_dir);
    let mut coordinator = LiveRevocationCoordinator::new();
    let receipt = coordinator.revoke(action, scope);
    let next_gen = prev.saturating_add(1).max(receipt.generation);

    // Atomic write-then-rename so concurrent 20 ms host pollers never observe truncated/stale bytes.
    let tmp_path = config_dir.join(format!(
        ".{POLICY_GENERATION_FILE}.tmp.{}",
        std::process::id()
    ));
    fs::write(&tmp_path, format!("cutoff-gen:{next_gen}\n"))?;
    fs::rename(&tmp_path, &path)?;
    Ok(next_gen)
}

/// Checks whether a live mutual-TLS desktop peer identified by `peer_fp` is currently authorized
/// by both `trust-store.json` and (if present) `access-policy.json` in `config_dir`.
///
/// # Errors
///
/// Returns a human-readable denial reason string if the peer is unknown, revoked, blocked,
/// expired, or restricted to an apps-only / selected-apps policy without Desktop access.
pub(crate) fn authorize_live_desktop_peer(
    config_dir: &Path,
    peer_fp: &DeviceFingerprint,
    requested_features: quickmote_protocol::FeatureFlags,
) -> Result<quickmote_protocol::FeatureFlags, String> {
    let trust_path = config_dir.join(TRUST_STORE_FILE);
    let trust = FileTrustStore::open(&trust_path)
        .map_err(|err| format!("failed to open host trust store: {err}"))?;
    let policy_path = config_dir.join(ACCESS_POLICY_FILE);
    if policy_path.exists() {
        let policy_store = FileAccessPolicyStore::open(&policy_path)
            .map_err(|err| format!("failed to open host access policy store: {err}"))?;
        policy_store
            .authorize_session_v2(
                &trust,
                peer_fp,
                RequestedSessionKind::Desktop,
                None,
                unix_now_secs(),
            )
            .map_err(|err| err.to_string())?;
    }
    let authorized = trust
        .authorize_connection(peer_fp, requested_features)
        .map_err(|err| err.to_string())?;
    Ok(authorized.effective_features)
}

/// Checks whether a live mutual-TLS Seamless Apps peer identified by `peer_fp` is currently
/// authorized by both `trust-store.json` and `access-policy.json` in `config_dir`.
///
/// Legacy v0.1.5 pairings with no explicit v2 access policy are strictly denied so existing
/// Desktop-only pairings are never silently widened into Seamless Apps access.
///
/// # Errors
///
/// Returns a human-readable denial reason string if the peer is unknown, revoked, lacks an
/// explicit v2 policy, or is blocked/expired/restricted to Desktop-only access.
pub(crate) fn authorize_live_apps_peer(
    config_dir: &Path,
    peer_fp: &DeviceFingerprint,
    requested_features: FeatureFlags,
) -> Result<(FeatureFlags, String, Option<PeerAccessPolicy>), String> {
    let trust_path = config_dir.join(TRUST_STORE_FILE);
    let trust = FileTrustStore::open(&trust_path)
        .map_err(|err| format!("failed to open host trust store: {err}"))?;
    let Some(device) = trust.get_by_fingerprint(peer_fp) else {
        return Err(
            "unpaired device fingerprint: Tailscale membership alone does not grant host access"
                .to_string(),
        );
    };
    if device.revoked {
        return Err(format!(
            "device `{}` trust has been revoked",
            device.device_id
        ));
    }
    let policy_path = config_dir.join(ACCESS_POLICY_FILE);
    let policy_store = FileAccessPolicyStore::open(&policy_path)
        .map_err(|err| format!("failed to open host access policy store: {err}"))?;
    let Some(existing_policy) = policy_store.get_policy(&device.device_id) else {
        return Err(LEGACY_PEER_APPS_DENIED_ERROR.to_string());
    };
    let auth = if existing_policy.preset == PermissionPreset::SelectedApps {
        let first_allowed = existing_policy.allowed_app_ids.first().map(String::as_str);
        policy_store
            .authorize_session_v2(
                &trust,
                peer_fp,
                RequestedSessionKind::SelectedApp,
                first_allowed,
                unix_now_secs(),
            )
            .map_err(|err| err.to_string())?
    } else {
        policy_store
            .authorize_session_v2(
                &trust,
                peer_fp,
                RequestedSessionKind::AppsCatalog,
                None,
                unix_now_secs(),
            )
            .map_err(|err| err.to_string())?
    };
    let mut effective_bits = requested_features.bits();
    if !auth
        .policy
        .capabilities
        .contains(AccessCapability::AppsInput)
    {
        effective_bits &= !(FeatureFlags::INPUT_CONTROL.bits()
            | FeatureFlags::TOUCHPAD_MULTITOUCH.bits()
            | FeatureFlags::RELATIVE_POINTER.bits());
    }
    if !auth
        .policy
        .capabilities
        .contains(AccessCapability::ClipboardText)
    {
        effective_bits &=
            !(FeatureFlags::CLIPBOARD_TEXT.bits() | FeatureFlags::RICH_CLIPBOARD.bits());
    }
    Ok((
        FeatureFlags::from_bits(effective_bits),
        device.device_id.clone(),
        Some(auth.policy),
    ))
}

/// Validates and authorizes a live remote `apps launch` request on the host against
/// `trust-store.json`, `access-policy.json`, and [`GuestBoundaryEnforcer`].
///
/// # Errors
///
/// Returns a sanitized error message if arguments are unsafe, the peer lacks a v2 Apps policy,
/// the requested `app_id` is outside a Selected-Apps allowlist, or guest isolation is refused.
pub(crate) fn authorize_live_apps_launch_on_host(
    config_dir: &Path,
    peer_fp: &DeviceFingerprint,
    app_id: &str,
    project_id: Option<&str>,
    matrix: &HostCapabilityMatrix,
) -> Result<AuthorizedSessionV2, String> {
    validate_launch_arguments(app_id, project_id).map_err(|err| err.to_string())?;
    let trust_path = config_dir.join(TRUST_STORE_FILE);
    let trust = FileTrustStore::open(&trust_path)
        .map_err(|err| format!("failed to open host trust store: {err}"))?;
    let Some(device) = trust.get_by_fingerprint(peer_fp) else {
        return Err(
            "unpaired device fingerprint: Tailscale membership alone does not grant host access"
                .to_string(),
        );
    };
    if device.revoked {
        return Err(format!(
            "device `{}` trust has been revoked",
            device.device_id
        ));
    }
    let policy_path = config_dir.join(ACCESS_POLICY_FILE);
    let policy_store = FileAccessPolicyStore::open(&policy_path)
        .map_err(|err| format!("failed to open host access policy store: {err}"))?;
    let Some(existing_policy) = policy_store.get_policy(&device.device_id) else {
        return Err(LEGACY_PEER_APPS_DENIED_ERROR.to_string());
    };
    let req_kind = if existing_policy.preset == PermissionPreset::SelectedApps {
        RequestedSessionKind::SelectedApp
    } else {
        RequestedSessionKind::AppWindow
    };
    let auth = policy_store
        .authorize_session_v2(&trust, peer_fp, req_kind, Some(app_id), unix_now_secs())
        .map_err(|err| err.to_string())?;
    if auth.policy.role == Role::Guest && auth.policy.preset == PermissionPreset::SelectedApps {
        let allowlist: BTreeSet<String> = auth.policy.allowed_app_ids.iter().cloned().collect();
        let enforcer = GuestBoundaryEnforcer::new(matrix.clone(), allowlist);
        match enforcer.evaluate_guest_access(app_id) {
            GuestSharingDecision::AllowedIsolated { .. } => {}
            GuestSharingDecision::RefusedLimitedHost(msg) => return Err(msg.en),
            GuestSharingDecision::RefusedAppOutsideBoundary(denied) => {
                return Err(format!(
                    "application `{denied}` is outside guest Selected-Apps boundary"
                ));
            }
        }
    }
    Ok(auth)
}

/// Safely spawns an application exclusively from a host-scanned [`AppEntry`], never invoking a
/// shell or passing untrusted client command strings.
///
/// # Errors
///
/// Returns an error string if the entry refers to Quickmote itself, has an invalid launch command,
/// or spawning fails.
pub(crate) fn spawn_catalog_app_safely(entry: &AppEntry) -> Result<(), String> {
    if is_quickmote_self_app(&entry.app_id, &entry.name, &entry.launch_command) {
        return Err("Quickmote cannot be launched or captured as a Seamless App".to_string());
    }
    match entry.os_kind {
        HostOsFamily::MacOs => {
            let mut cmd = Command::new("open");
            cmd.arg("-g"); // Leave the physical user's foreground app in place.
            if !entry.launch_command.trim().is_empty() && Path::new(&entry.launch_command).exists()
            {
                cmd.arg("-a").arg(&entry.launch_command);
            } else if !entry.app_id.starts_with("macos.bundle.") {
                cmd.arg("-b").arg(&entry.app_id);
            } else {
                return Err(format!(
                    "application `{}` has no launchable macOS bundle path",
                    sanitize_text(&entry.app_id)
                ));
            }
            let mut child = cmd
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|err| format!("failed to launch macOS app: {err}"))?;
            let _ = std::thread::Builder::new()
                .name("quickmote-app-reaper".to_string())
                .spawn(move || {
                    let _ = child.wait();
                });
            Ok(())
        }
        HostOsFamily::LinuxWayland => Err("Linux app launches require an isolated kiosk".into()),
        HostOsFamily::WindowsPlanned => {
            Err("Windows Seamless Apps launching is planned and not yet available".to_string())
        }
    }
}

pub(crate) fn parse_desktop_exec_argv(exec: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    for ch in exec.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && !in_single {
            escaped = true;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            continue;
        }
        if ch.is_whitespace() && !in_single && !in_double {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }

    tokens
        .into_iter()
        .filter(|tok| {
            !matches!(
                tok.as_str(),
                "%f" | "%F"
                    | "%u"
                    | "%U"
                    | "%d"
                    | "%D"
                    | "%n"
                    | "%N"
                    | "%i"
                    | "%c"
                    | "%k"
                    | "%v"
                    | "%m"
                    | "--file-forwarding"
                    | "@@"
                    | "@@u"
                    | "@@U"
                    | "@@f"
                    | "@@F"
            )
        })
        .collect()
}

/// Lazily scans application entries from explicit directories using [`AppCatalog`], always
/// strictly excluding Quickmote itself.
#[must_use]
pub fn scan_app_catalog_in_dirs(
    host_device_id: &str,
    os_family: HostOsFamily,
    dirs: &[&Path],
) -> AppCatalog {
    let discovered = match os_family {
        HostOsFamily::MacOs => AppCatalog::scan_macos_app_bundles(host_device_id, dirs),
        HostOsFamily::LinuxWayland => AppCatalog::scan_linux_desktop_entries(host_device_id, dirs),
        HostOsFamily::WindowsPlanned => Vec::new(),
    };
    let mut catalog = AppCatalog::new();
    catalog.ingest_discovered(host_device_id, discovered);
    catalog
}

/// Lazily discovers local applications for the current host OS (`/Applications` + `~/Applications`
/// on macOS; XDG `.desktop` directories on Linux), strictly excluding Quickmote itself.
#[must_use]
pub fn scan_local_app_catalog(host_device_id: &str) -> AppCatalog {
    let matrix = detect_host_capability_matrix();
    let dirs = default_local_app_dirs(matrix.os_family);
    let refs: Vec<&Path> = dirs.iter().map(PathBuf::as_path).collect();
    if matrix.os_family == HostOsFamily::LinuxWayland {
        let options = quickmote_apps::catalog::LinuxDesktopScanOptions::from_live_env();
        let discovered =
            AppCatalog::scan_linux_desktop_entries_with_options(host_device_id, &refs, &options);
        let mut catalog = AppCatalog::new();
        catalog.ingest_discovered(host_device_id, discovered);
        catalog
    } else {
        scan_app_catalog_in_dirs(host_device_id, matrix.os_family, &refs)
    }
}

fn default_local_app_dirs(os_family: HostOsFamily) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    match os_family {
        HostOsFamily::MacOs => {
            dirs.push(PathBuf::from("/Applications"));
            if let Some(home) = std::env::var_os("HOME") {
                dirs.push(PathBuf::from(home).join("Applications"));
            }
        }
        HostOsFamily::LinuxWayland => {
            if let Some(home) = std::env::var_os("HOME") {
                dirs.push(PathBuf::from(home).join(".local/share/applications"));
            }
            if let Ok(xdg_dirs) = std::env::var("XDG_DATA_DIRS") {
                for entry in xdg_dirs.split(':').filter(|s| !s.trim().is_empty()) {
                    let candidate = PathBuf::from(entry).join("applications");
                    if !dirs.contains(&candidate) {
                        dirs.push(candidate);
                    }
                }
            }
            for fallback in [
                PathBuf::from("/usr/local/share/applications"),
                PathBuf::from("/usr/share/applications"),
            ] {
                if !dirs.contains(&fallback) {
                    dirs.push(fallback);
                }
            }
        }
        HostOsFamily::WindowsPlanned => {}
    }
    dirs
}

/// Strictly validates structured `apps launch` arguments (`app_id` and optional `project_id`),
/// rejecting Quickmote self-launch, shell metacharacters, whitespace command injection, and path
/// traversal.
///
/// # Errors
///
/// Returns [`M2Error::Cli`] when any argument contains unsafe or disallowed syntax.
pub fn validate_launch_arguments(app_id: &str, project_id: Option<&str>) -> Result<(), M2Error> {
    let trimmed_app = app_id.trim();
    if trimmed_app.is_empty() {
        return Err(M2Error::Cli("`--app` must not be empty".to_string()));
    }
    if is_quickmote_self_app(trimmed_app, trimmed_app, trimmed_app) {
        return Err(M2Error::Cli(
            "Quickmote cannot be launched or captured as a Seamless App".to_string(),
        ));
    }
    if contains_unsafe_launch_chars(trimmed_app)
        || trimmed_app.contains("..")
        || trimmed_app.contains('/')
        || trimmed_app.contains('\\')
        || trimmed_app.chars().any(char::is_whitespace)
    {
        return Err(M2Error::Cli(format!(
            "rejected unsafe `--app` identifier `{}` (arbitrary commands and paths are forbidden)",
            sanitize_text(trimmed_app)
        )));
    }

    if let Some(project) = project_id {
        let trimmed_proj = project.trim();
        if trimmed_proj.is_empty() {
            return Err(M2Error::Cli("`--project` must not be empty".to_string()));
        }
        if contains_unsafe_launch_chars(trimmed_proj)
            || trimmed_proj.contains("..")
            || trimmed_proj.chars().any(char::is_control)
        {
            return Err(M2Error::Cli(format!(
                "rejected unsafe `--project` identifier `{}` (shell metacharacters and path traversal are forbidden)",
                sanitize_text(trimmed_proj)
            )));
        }
    }
    Ok(())
}

fn contains_unsafe_launch_chars(input: &str) -> bool {
    input.chars().any(|c| {
        matches!(
            c,
            ';' | '|'
                | '&'
                | '$'
                | '`'
                | '>'
                | '<'
                | '\n'
                | '\r'
                | '\0'
                | '('
                | ')'
                | '{'
                | '}'
                | '\''
                | '"'
        )
    })
}

/// Loads persisted portable workspace definitions from `path` into a [`WorkspaceStore`].
///
/// Returns an empty [`WorkspaceStore`] when `path` does not exist.
///
/// # Errors
///
/// Returns [`M2Error::Io`] or [`M2Error::Cli`] if an existing file cannot be read or parsed.
pub fn load_workspace_store(path: &Path) -> Result<WorkspaceStore, M2Error> {
    if !path.exists() {
        return Ok(WorkspaceStore::new());
    }
    let raw = fs::read_to_string(path)?;
    let root = parse_json(&raw)
        .map_err(|err| M2Error::Cli(format!("invalid `{WORKSPACES_FILE}` JSON: {err}")))?;
    let mut store = WorkspaceStore::new();
    let Some(items) = root.get("workspaces").and_then(JsonValue::as_array) else {
        return Ok(store);
    };
    for item in items {
        let Some(ws_id) = item.get("workspace_id").and_then(JsonValue::as_str) else {
            continue;
        };
        let Some(name) = item.get("name").and_then(JsonValue::as_str) else {
            continue;
        };
        let suppress_preflight_warning = item
            .get("suppress_preflight_warning")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        let mut intents = Vec::new();
        if let Some(raw_intents) = item.get("intents").and_then(JsonValue::as_array) {
            for raw_intent in raw_intents {
                let Some(intent_id) = raw_intent.get("intent_id").and_then(JsonValue::as_str)
                else {
                    continue;
                };
                let Some(host_device_id) =
                    raw_intent.get("host_device_id").and_then(JsonValue::as_str)
                else {
                    continue;
                };
                let Some(app_id) = raw_intent.get("app_id").and_then(JsonValue::as_str) else {
                    continue;
                };
                let project_shortcut_id = raw_intent
                    .get("project_shortcut_id")
                    .and_then(JsonValue::as_str)
                    .map(ToString::to_string);
                let profile_name = raw_intent
                    .get("profile_name")
                    .and_then(JsonValue::as_str)
                    .map(ToString::to_string);
                let device_unavailable_placeholder = raw_intent
                    .get("device_unavailable_placeholder")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(false);
                intents.push(WorkspaceLaunchIntent {
                    intent_id: intent_id.to_string(),
                    host_device_id: host_device_id.to_string(),
                    app_id: app_id.to_string(),
                    project_shortcut_id,
                    profile_name,
                    device_unavailable_placeholder,
                });
            }
        }
        store.upsert(WorkspaceDefinition {
            workspace_id: ws_id.to_string(),
            name: name.to_string(),
            intents,
            suppress_preflight_warning,
        });
    }
    Ok(store)
}

/// Persists `store` to `path` as sanitized JSON (`workspaces.json`).
///
/// # Errors
///
/// Returns [`M2Error::Io`] if parent directory creation or file writing fails.
pub fn save_workspace_store(path: &Path, store: &WorkspaceStore) -> Result<(), M2Error> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let rendered = render_workspaces(store, OutputFormat::Json);
    fs::write(path, rendered)?;
    Ok(())
}

/// Executes a parsed `quickmote-cli apps ...` subcommand asynchronously, routing remote targets
/// over live mutual-TLS QUIC v1.1 (`AppsEnvelope` TLVs + prefixed unidirectional streams) while
/// preserving local execution for `"local"` / omitted targets and offline headless plans.
///
/// # Errors
///
/// Returns [`M2Error`] if target resolution, QUIC connection, host v2 access authorization,
/// protocol v1.1 capability check, or argument validation fails.
pub async fn run_apps_cli_async(
    config: &AppsCliConfig,
    shutdown: Option<watch::Receiver<bool>>,
) -> Result<String, M2Error> {
    match &config.action {
        AppsAction::Capabilities | AppsAction::LockState | AppsAction::Workspaces => {
            run_apps_cli(config)
        }
        AppsAction::Catalog {
            target: Some(target_str),
            search,
            include_running: _,
            allow_loopback,
        } if target_str != "local" => {
            run_remote_apps_catalog(
                target_str,
                search.as_deref(),
                *allow_loopback,
                config.config_dir.as_deref(),
                config.output_format,
            )
            .await
        }
        AppsAction::Catalog { .. } => run_apps_cli(config),
        AppsAction::Windows {
            target: Some(target_str),
            allow_loopback,
        } if target_str != "local" => {
            run_remote_apps_windows(
                target_str,
                *allow_loopback,
                config.config_dir.as_deref(),
                config.output_format,
            )
            .await
        }
        AppsAction::Windows { .. } => run_apps_cli(config),
        AppsAction::Launch {
            target,
            app_id,
            render,
            viewer_bin,
            lang,
            input_mode,
            project_id,
            policy,
            allow_loopback,
            portable,
        } => {
            validate_launch_arguments(app_id, project_id.as_deref())?;
            if target == "local" && *render == RenderSinkChoice::Headless {
                return run_apps_cli(config);
            }
            let dir = resolve_effective_config_dir(config.config_dir.as_deref())?;
            let resolved = match crate::m6_mvp::resolve_apps_connect_target(target, &dir) {
                Ok(target_info) => target_info,
                Err(err) => {
                    if *render != RenderSinkChoice::Headless {
                        return Err(err);
                    }
                    return run_apps_cli(config);
                }
            };
            let connect_res =
                connect_live_apps_session(&resolved, &dir, *allow_loopback, *portable).await;
            let session = match connect_res {
                Ok(session) => session,
                Err(err) => {
                    if *render != RenderSinkChoice::Headless || is_definitive_remote_rejection(&err)
                    {
                        return Err(err);
                    }
                    return run_apps_cli(config);
                }
            };
            run_remote_apps_launch(
                session,
                &resolved,
                app_id,
                *render,
                viewer_bin.clone(),
                *lang,
                *input_mode,
                project_id.as_deref(),
                *policy,
                *allow_loopback,
                config.output_format,
                shutdown,
            )
            .await
        }
    }
}

fn is_definitive_remote_rejection(err: &M2Error) -> bool {
    matches!(
        err,
        M2Error::Transport(
            TransportError::AccessDenied(_)
                | TransportError::Negotiation(_)
                | TransportError::VersionMismatch { .. }
                | TransportError::Tls(_)
                | TransportError::Protocol(_)
        ) | M2Error::Mvp(MvpError::Unauthorized(_))
    )
}

async fn connect_live_apps_session(
    resolved: &crate::m6_mvp::ResolvedConnectTarget,
    config_dir: &Path,
    allow_loopback: bool,
    portable: bool,
) -> Result<ClientVideoSession, M2Error> {
    let storage_mode = if portable {
        StorageMode::PortableEphemeral
    } else {
        StorageMode::Persistent {
            dir: config_dir.to_path_buf(),
        }
    };
    let identity = load_or_create_identity(&storage_mode, "quickmote-client")?;
    let client_tls = EphemeralIdentity::from_der(identity.cert_der, identity.key_der)?;
    let network_policy = if allow_loopback {
        NetworkPolicy::TailscaleOrLoopback
    } else {
        NetworkPolicy::TailscaleOnly
    };
    let trust_policy = match resolved.pinned_fingerprint {
        Some(fp) => TrustPolicy::PinnedFingerprint(fp),
        None => TrustPolicy::PrototypeTrustOnFirstUse,
    };
    // App sessions must not mirror the physical desktop clipboard, including on older hosts.
    let offer = crate::runner::negotiation_offer_for_apps(true, false, Codec::H264);
    let session = ClientVideoSession::connect_with_identity(
        resolved.socket_addr,
        ClientConnectConfig {
            offer,
            preferred_width: 0,
            preferred_height: 0,
            preferred_fps: 0,
            network_policy,
            trust_policy,
            reassembler: FrameReassemblerConfig::low_latency(),
        },
        TransportTimeouts::default(),
        Some(&client_tls),
    )
    .await?;

    if session.negotiated().version < ProtocolVersion::V1_1
        || !session
            .negotiated()
            .active_features
            .contains(FeatureFlags::APPS_SESSION)
    {
        session.close();
        return Err(M2Error::Cli(REMOTE_APPS_V1_0_HOST_ERROR.to_string()));
    }
    Ok(session)
}

async fn recv_remote_apps_uni_payload(
    session: &mut ClientVideoSession,
    expected_preamble: StreamPreamble,
) -> Result<String, M2Error> {
    let conn = session.connection().clone();
    let mut saw_session_end: Option<String> = None;

    let mut recv_stream = tokio::time::timeout(REMOTE_APPS_RESPONSE_TIMEOUT, async {
        loop {
            tokio::select! {
                uni_res = accept_prefixed_uni_stream(&conn) => {
                    match uni_res {
                        Ok((preamble, recv)) if preamble == expected_preamble => {
                            return Ok(recv);
                        }
                        Ok((other, _)) => {
                            return Err(M2Error::Cli(format!(
                                "unexpected Seamless Apps stream preamble from host: {other:?}"
                            )));
                        }
                        Err(err) => {
                            if let Some(reason) = saw_session_end.take() {
                                return Err(M2Error::Transport(TransportError::SessionEnded(reason)));
                            }
                            return Err(M2Error::Transport(err));
                        }
                    }
                }
                ctrl_res = session.recv_control_message() => {
                    match ctrl_res {
                        Ok(ControlMessage::AppsEnvelope { tlvs, .. }) => {
                            if let Some(err_tlv) =
                                tlvs.iter().find(|t| t.tag == TLV_APPS_RESP_ERROR)
                            {
                                let msg = String::from_utf8_lossy(&err_tlv.value).into_owned();
                                return Err(M2Error::Cli(msg));
                            }
                        }
                        Ok(ControlMessage::AccessDenied { reason }) => {
                            return Err(M2Error::Transport(TransportError::AccessDenied(reason)));
                        }
                        Ok(ControlMessage::SessionEnd { reason })
                        | Ok(ControlMessage::SessionCancel { reason }) => {
                            saw_session_end = Some(reason);
                            // The host may send SessionEnd immediately after finishing the
                            // unidirectional response stream; wait briefly for the uni stream
                            // before surfacing SessionEnded.
                            break;
                        }
                        Ok(_) => {}
                        Err(_) => {
                            break;
                        }
                    }
                }
            }
        }

        // Control stream ended or signaled SessionEnd; still accept any in-flight uni stream.
        match tokio::time::timeout(Duration::from_secs(2), accept_prefixed_uni_stream(&conn)).await
        {
            Ok(Ok((preamble, recv))) if preamble == expected_preamble => Ok(recv),
            Ok(Ok((other, _))) => Err(M2Error::Cli(format!(
                "unexpected Seamless Apps stream preamble from host: {other:?}"
            ))),
            Ok(Err(err)) => {
                if let Some(reason) = saw_session_end {
                    Err(M2Error::Transport(TransportError::SessionEnded(reason)))
                } else {
                    Err(M2Error::Transport(err))
                }
            }
            Err(_) => Err(M2Error::Transport(TransportError::SessionEnded(
                saw_session_end.unwrap_or_else(|| {
                    "host closed Seamless Apps session without response payload".to_string()
                }),
            ))),
        }
    })
    .await
    .map_err(|_| M2Error::Cli("timed out waiting for Seamless Apps response from host".to_string()))??;

    let bytes = tokio::time::timeout(
        REMOTE_APPS_RESPONSE_TIMEOUT,
        recv_stream.read_to_end(MAX_REMOTE_APPS_RESPONSE_BYTES),
    )
    .await
    .map_err(|_| M2Error::Cli("timed out reading Seamless Apps response stream".to_string()))?
    .map_err(|err| {
        M2Error::Cli(format!(
            "failed to read Seamless Apps response stream: {err}"
        ))
    })?;

    String::from_utf8(bytes).map_err(|err| {
        M2Error::Cli(format!(
            "host returned invalid UTF-8 Seamless Apps payload: {err}"
        ))
    })
}

async fn run_remote_apps_catalog(
    target: &str,
    search: Option<&str>,
    allow_loopback: bool,
    config_dir: Option<&Path>,
    format: OutputFormat,
) -> Result<String, M2Error> {
    let dir = resolve_effective_config_dir(config_dir)?;
    let resolved = crate::m6_mvp::resolve_apps_connect_target(target, &dir)?;
    let mut session = connect_live_apps_session(&resolved, &dir, allow_loopback, false).await?;

    let search_bytes = search.unwrap_or("").as_bytes().to_vec();
    session
        .send_apps_envelope(vec![TlvField {
            tag: TLV_APPS_REQ_CATALOG,
            flags: 0,
            value: search_bytes,
        }])
        .await?;

    let payload =
        recv_remote_apps_uni_payload(&mut session, StreamPreamble::CatalogLowPriority).await;
    session.close();
    let json_text = payload?;

    match format {
        OutputFormat::Json => Ok(ensure_trailing_newline(json_text)),
        OutputFormat::Text => render_catalog_text_from_json(&json_text, &resolved.display_name),
    }
}

async fn run_remote_apps_windows(
    target: &str,
    allow_loopback: bool,
    config_dir: Option<&Path>,
    format: OutputFormat,
) -> Result<String, M2Error> {
    let dir = resolve_effective_config_dir(config_dir)?;
    let resolved = crate::m6_mvp::resolve_apps_connect_target(target, &dir)?;
    let mut session = connect_live_apps_session(&resolved, &dir, allow_loopback, false).await?;

    session
        .send_apps_envelope(vec![TlvField {
            tag: TLV_APPS_REQ_WINDOWS,
            flags: 0,
            value: Vec::new(),
        }])
        .await?;

    let payload =
        recv_remote_apps_uni_payload(&mut session, StreamPreamble::CatalogLowPriority).await;
    session.close();
    let json_text = payload?;

    match format {
        OutputFormat::Json => Ok(ensure_trailing_newline(json_text)),
        OutputFormat::Text => render_windows_text_from_json(&json_text),
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_remote_apps_launch(
    mut session: ClientVideoSession,
    resolved: &crate::m6_mvp::ResolvedConnectTarget,
    app_id: &str,
    render: RenderSinkChoice,
    viewer_bin: Option<PathBuf>,
    lang: crate::cli::ViewerLang,
    input_mode: crate::cli::InputModeChoice,
    project_id: Option<&str>,
    policy: AppsLaunchPolicyChoice,
    allow_loopback: bool,
    format: OutputFormat,
    shutdown: Option<watch::Receiver<bool>>,
) -> Result<String, M2Error> {
    let stream_requested = render != RenderSinkChoice::Headless;
    let project_json = match project_id {
        Some(pid) => json_quote(pid),
        None => "null".to_string(),
    };
    let req_json = format!(
        "{{\"app_id\":{},\"project_id\":{},\"policy\":{},\"stream\":{stream_requested}}}",
        json_quote(app_id),
        project_json,
        json_quote(policy.as_str()),
    );
    session
        .send_apps_envelope(vec![TlvField {
            tag: TLV_APPS_REQ_LAUNCH,
            flags: 0,
            value: req_json.into_bytes(),
        }])
        .await?;

    let ack_text =
        match recv_remote_apps_uni_payload(&mut session, StreamPreamble::AppsControl).await {
            Ok(text) => text,
            Err(err) => {
                session.close();
                return Err(err);
            }
        };

    let parsed_ack = parse_json(&ack_text)
        .map_err(|err| M2Error::Cli(format!("invalid host launch ack JSON: {err}")))?;
    let launched = parsed_ack
        .get("launched")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    if !launched {
        let reason = parsed_ack
            .get("error")
            .and_then(JsonValue::as_str)
            .unwrap_or("host declined Seamless App launch");
        session.close();
        return Err(M2Error::Cli(reason.to_string()));
    }

    if !stream_requested {
        session.close();
        return match format {
            OutputFormat::Json => Ok(ensure_trailing_newline(ack_text)),
            OutputFormat::Text => render_launch_ack_text_from_json(&ack_text),
        };
    }

    let ack_width = json_u32(parsed_ack.get("width"));
    let app_resize = parsed_ack
        .get("app_resize")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    let ack_height = json_u32(parsed_ack.get("height"));
    let ack_fps = json_u32(parsed_ack.get("fps")).filter(|&f| f > 0);
    let ack_codec = parsed_ack
        .get("codec")
        .and_then(JsonValue::as_str)
        .and_then(|raw| match raw.trim().to_ascii_lowercase().as_str() {
            "h264" => Some(Codec::H264),
            "hevc" | "h265" => Some(Codec::Hevc),
            "av1" => Some(Codec::Av1),
            _ => None,
        });
    let override_dims = ack_width
        .zip(ack_height)
        .and_then(|(w, h)| VideoDimensions::new(w, h).ok());

    let client_cli_cfg = ClientCliConfig {
        connect: resolved.socket_addr,
        allow_loopback,
        fingerprint: resolved.pinned_fingerprint,
        decoder: DecoderChoice::Auto,
        render,
        viewer_bin,
        lang,
        max_frames: 0,
        preferred_width: 0,
        preferred_height: 0,
        enable_input: true,
        input_mode,
        idle_timeout_secs: DEFAULT_MAX_IDLE_TIMEOUT.as_secs(),
        output_format: format,
    };
    let window_title = format!("{} - {}", resolved.display_name, sanitize_text(app_id));
    let report = crate::runner::run_connected_client_session_with_video(
        session,
        &client_cli_cfg,
        Some(&window_title),
        "apps-launch",
        override_dims,
        ack_fps,
        ack_codec,
        app_resize,
        None,
        shutdown,
    )
    .await?;
    if render == RenderSinkChoice::StdioPipe {
        return Ok(String::new());
    }
    match format {
        OutputFormat::Json => Ok(render_m2_report_json(&report)),
        OutputFormat::Text => Ok(render_m2_report_text(&report)),
    }
}

fn ensure_trailing_newline(mut text: String) -> String {
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text
}

fn json_u32(val: Option<&JsonValue>) -> Option<u32> {
    match val {
        Some(JsonValue::Number(raw)) => raw.parse::<u32>().ok(),
        _ => None,
    }
}

fn render_catalog_text_from_json(json_text: &str, fallback_host: &str) -> Result<String, M2Error> {
    let root = parse_json(json_text)
        .map_err(|err| M2Error::Cli(format!("invalid remote catalog JSON: {err}")))?;
    let apps = root
        .get("apps")
        .and_then(JsonValue::as_array)
        .unwrap_or(&[]);
    let host_name = apps
        .first()
        .and_then(|item| item.get("host_name"))
        .and_then(JsonValue::as_str)
        .unwrap_or(fallback_host);
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Quickmote Seamless Apps Catalog ({} apps on {})",
        apps.len(),
        sanitize_text(host_name)
    );
    for item in apps {
        let name = item.get("name").and_then(JsonValue::as_str).unwrap_or("");
        let app_id = item.get("app_id").and_then(JsonValue::as_str).unwrap_or("");
        let os_kind = item
            .get("os_kind")
            .and_then(JsonValue::as_str)
            .unwrap_or("unknown");
        let _ = writeln!(
            out,
            "  - {} ({}) [os={}]",
            sanitize_text(name),
            sanitize_text(app_id),
            sanitize_text(os_kind)
        );
    }
    Ok(out)
}

fn render_windows_text_from_json(json_text: &str) -> Result<String, M2Error> {
    let root = parse_json(json_text)
        .map_err(|err| M2Error::Cli(format!("invalid remote windows JSON: {err}")))?;
    let host_id = root
        .get("host_device_id")
        .and_then(JsonValue::as_str)
        .unwrap_or("remote");
    let count = root
        .get("windows")
        .and_then(JsonValue::as_array)
        .map_or(0, <[JsonValue]>::len);
    let notice_status = root
        .get("notice")
        .and_then(|n| n.get("status"))
        .and_then(JsonValue::as_str)
        .unwrap_or("unknown");
    let notice_en = root
        .get("notice")
        .and_then(|n| n.get("en"))
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    Ok(format!(
        "Quickmote Seamless Apps Windows (host={}): {count} live windows [{}]\n  {}\n",
        sanitize_text(host_id),
        sanitize_text(notice_status),
        sanitize_text(notice_en)
    ))
}

fn render_launch_ack_text_from_json(json_text: &str) -> Result<String, M2Error> {
    let root = parse_json(json_text)
        .map_err(|err| M2Error::Cli(format!("invalid remote launch ack JSON: {err}")))?;
    let app_id = root.get("app_id").and_then(JsonValue::as_str).unwrap_or("");
    let host_id = root
        .get("host_device_id")
        .and_then(JsonValue::as_str)
        .unwrap_or("remote");
    let streaming = root
        .get("streaming")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    Ok(format!(
        "Launched `{}` on `{}` (streaming={streaming})\n",
        sanitize_text(app_id),
        sanitize_text(host_id)
    ))
}

/// Renders a list of discovered [`AppEntry`] items into the canonical Seamless Apps catalog JSON.
pub(crate) fn render_catalog_json(
    entries: &[&AppEntry],
    host_name: &str,
    matrix: &HostCapabilityMatrix,
) -> String {
    let os_kind_str = os_family_short_str(matrix.os_family);
    let mut out = String::new();
    out.push_str("{\n");
    let _ = writeln!(out, "  \"schema_version\": {SCHEMA_VERSION},");
    if entries.is_empty() {
        out.push_str("  \"apps\": [],\n");
    } else {
        out.push_str("  \"apps\": [\n");
        for (idx, entry) in entries.iter().enumerate() {
            write_catalog_entry_json(&mut out, entry, host_name, os_kind_str);
            if idx + 1 < entries.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ],\n");
    }
    out.push_str("  \"capabilities\": ");
    write_capabilities_object_json(&mut out, matrix, "  ");
    out.push_str("\n}\n");
    out
}

/// Renders the canonical Seamless Apps windows JSON for `host_device_id`.
pub(crate) fn render_windows_json(host_device_id: &str, matrix: &HostCapabilityMatrix) -> String {
    let (notice_status, notice_en, notice_pl) = windows_notice_for_matrix(matrix);
    let mut out = String::new();
    out.push_str("{\n");
    let _ = writeln!(out, "  \"schema_version\": {SCHEMA_VERSION},");
    let _ = writeln!(out, "  \"host_device_id\": {},", json_quote(host_device_id));
    out.push_str("  \"windows\": [],\n");
    out.push_str("  \"notice\": {\n");
    let _ = writeln!(out, "    \"status\": {},", json_quote(notice_status));
    let _ = writeln!(out, "    \"en\": {},", json_quote(notice_en));
    let _ = writeln!(out, "    \"pl\": {}", json_quote(notice_pl));
    out.push_str("  },\n");
    out.push_str("  \"capabilities\": ");
    write_capabilities_object_json(&mut out, matrix, "  ");
    out.push_str("\n}\n");
    out
}

/// Renders the host-side JSON acknowledgement sent over `StreamPreamble::AppsControl` in reply
/// to `TLV_APPS_REQ_LAUNCH`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_launch_ack_json(
    app_id: &str,
    host_device_id: &str,
    host_name: &str,
    policy: &str,
    project_id: Option<&str>,
    app_resize: bool,
    video_meta: Option<(u32, u32, u32, Codec)>,
) -> String {
    let streaming = video_meta.is_some();
    let mut out = String::new();
    out.push_str("{\n");
    let _ = writeln!(out, "  \"schema_version\": {SCHEMA_VERSION},");
    out.push_str("  \"launched\": true,\n");
    let _ = writeln!(out, "  \"app_id\": {},", json_quote(app_id));
    let _ = writeln!(out, "  \"streaming\": {streaming},");
    let _ = writeln!(out, "  \"host_device_id\": {},", json_quote(host_device_id));
    let _ = writeln!(out, "  \"host_name\": {},", json_quote(host_name));
    let _ = writeln!(out, "  \"policy\": {},", json_quote(policy));
    match project_id {
        Some(pid) => {
            let _ = writeln!(out, "  \"project_id\": {},", json_quote(pid));
        }
        None => out.push_str("  \"project_id\": null,\n"),
    }
    if let Some((w, h, fps, codec)) = video_meta {
        if app_resize {
            out.push_str("  \"app_resize\": true,\n");
        }
        let _ = writeln!(out, "  \"width\": {w},");
        let _ = writeln!(out, "  \"height\": {h},");
        let _ = writeln!(out, "  \"fps\": {fps},");
        let _ = writeln!(out, "  \"codec\": {},", json_quote(codec.as_str()));
    }
    out.push_str("  \"authorized\": true\n");
    out.push_str("}\n");
    out
}

const fn windows_notice_for_matrix(
    matrix: &HostCapabilityMatrix,
) -> (&'static str, &'static str, &'static str) {
    match matrix.os_family {
        HostOsFamily::MacOs if !matrix.apps_host_supported() => (
            "limited",
            "Seamless Apps window enumeration requires macOS 14.2 or newer (Desktop hosting remains available on macOS 13.0+).",
            "Wykrywanie okien Seamless Apps wymaga systemu macOS 14.2 lub nowszego (pulpit zdalny działa od macOS 13.0+).",
        ),
        HostOsFamily::MacOs => (
            "supported-shared-mirror",
            "macOS 14.2+ supports ScreenCaptureKit per-window capture on the shared Aqua desktop seat.",
            "System macOS 14.2+ obsługuje przechwytywanie pojedynczych okien ScreenCaptureKit na współdzielonej sesji Aqua.",
        ),
        HostOsFamily::LinuxWayland => (
            "DONE-LIMITED",
            "Ubuntu GNOME Wayland physical-window enumeration is DONE-LIMITED without compositor migration; independent nested Wayland session windows are fully supported.",
            "Wykrywanie fizycznych okien na Ubuntu GNOME Wayland ma status DONE-LIMITED bez migracji między kompozytorami; okna w niezależnych sesjach Wayland są w pełni obsługiwane.",
        ),
        HostOsFamily::WindowsPlanned => (
            "unsupported",
            "Windows Seamless Apps window enumeration adapter is planned and not yet available.",
            "Adapter wykrywania okien Windows Seamless Apps jest planowany i nie jest jeszcze dostępny.",
        ),
    }
}

fn run_apps_catalog(
    target: Option<&str>,
    search: Option<&str>,
    _include_running: bool,
    config_dir: Option<&Path>,
    format: OutputFormat,
) -> Result<String, M2Error> {
    let matrix = detect_host_capability_matrix();
    let dir = resolve_effective_config_dir(config_dir)?;
    let (host_device_id, host_name) = resolve_catalog_host_identity(&dir, target);

    let catalog = scan_local_app_catalog(&host_device_id);
    let query = CatalogQuery {
        search: search.map(ToString::to_string),
        ..CatalogQuery::default()
    };
    let entries = catalog.query(&query);

    let os_kind_str = os_family_short_str(matrix.os_family);

    match format {
        OutputFormat::Json => Ok(render_catalog_json(&entries, &host_name, &matrix)),
        OutputFormat::Text => {
            let mut out = String::new();
            let _ = writeln!(
                out,
                "Quickmote Seamless Apps Catalog ({} apps on {})",
                entries.len(),
                sanitize_text(&host_name)
            );
            for entry in entries {
                let _ = writeln!(
                    out,
                    "  - {} ({}) [os={}]",
                    sanitize_text(&entry.name),
                    sanitize_text(&entry.app_id),
                    os_kind_str
                );
            }
            Ok(out)
        }
    }
}

fn run_apps_windows(
    target: Option<&str>,
    config_dir: Option<&Path>,
    format: OutputFormat,
) -> Result<String, M2Error> {
    let matrix = detect_host_capability_matrix();
    let dir = resolve_effective_config_dir(config_dir)?;
    let (host_device_id, _) = resolve_catalog_host_identity(&dir, target);
    let (notice_status, notice_en, _) = windows_notice_for_matrix(&matrix);

    match format {
        OutputFormat::Json => Ok(render_windows_json(&host_device_id, &matrix)),
        OutputFormat::Text => Ok(format!(
            "Quickmote Seamless Apps Windows (host={}): 0 live windows [{}]\n  {}\n",
            sanitize_text(&host_device_id),
            notice_status,
            notice_en
        )),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_apps_launch(
    target: &str,
    app_id: &str,
    render: crate::cli::RenderSinkChoice,
    lang: crate::cli::ViewerLang,
    input_mode: crate::cli::InputModeChoice,
    project_id: Option<&str>,
    policy_choice: AppsLaunchPolicyChoice,
    allow_loopback: bool,
    portable: bool,
    config_dir: Option<&Path>,
    format: OutputFormat,
) -> Result<String, M2Error> {
    validate_launch_arguments(app_id, project_id)?;

    let matrix = detect_host_capability_matrix();
    let dir = resolve_effective_config_dir(config_dir)?;
    let trust_path = dir.join(TRUST_STORE_FILE);
    let policy_path = dir.join(ACCESS_POLICY_FILE);

    let mut authorized = true;
    if trust_path.exists() {
        let trust = FileTrustStore::open(&trust_path)?;
        if let Some(device) = trust
            .get_by_id(target)
            .or_else(|| trust.list_all().into_iter().find(|d| d.name == target))
        {
            let policy_store = FileAccessPolicyStore::open(&policy_path)?;
            let req_kind = match policy_store.get_policy(&device.device_id) {
                Some(p) if p.preset == PermissionPreset::SelectedApps => {
                    RequestedSessionKind::SelectedApp
                }
                _ => RequestedSessionKind::AppWindow,
            };
            let auth = policy_store.authorize_session_v2(
                &trust,
                &device.fingerprint,
                req_kind,
                Some(app_id),
                unix_now_secs(),
            )?;

            if auth.policy.role == Role::Guest
                && auth.policy.preset == PermissionPreset::SelectedApps
            {
                let allowlist: BTreeSet<String> =
                    auth.policy.allowed_app_ids.iter().cloned().collect();
                let enforcer = GuestBoundaryEnforcer::new(matrix.clone(), allowlist);
                match enforcer.evaluate_guest_access(app_id) {
                    GuestSharingDecision::AllowedIsolated { .. } => {}
                    GuestSharingDecision::RefusedLimitedHost(msg) => {
                        return Err(M2Error::Mvp(MvpError::Unauthorized(msg.en)));
                    }
                    GuestSharingDecision::RefusedAppOutsideBoundary(denied) => {
                        return Err(M2Error::Mvp(MvpError::Unauthorized(format!(
                            "application `{denied}` is outside guest Selected-Apps boundary"
                        ))));
                    }
                }
            }
            authorized = true;
        }
    }

    let policy_resolver = LaunchPolicyResolver::new(policy_choice.to_launch_policy());
    let effective_policy = policy_resolver.resolve(target, app_id);
    let mut launch_resolver = LaunchResolver::new();
    let decision = launch_resolver.resolve(
        LaunchDedupeKey {
            host_device_id: target.to_string(),
            app_id: app_id.to_string(),
            shortcut_id: project_id.map(ToString::to_string),
        },
        effective_policy,
        MultiMatchPreference::Picker,
        &[],
    );

    let (decision_str, launch_token) = match decision {
        LaunchDecision::LaunchNew { launch_token } => ("launch_new", Some(launch_token)),
        LaunchDecision::AttachExisting(_) => ("attach_existing", None),
        LaunchDecision::PromptPicker(_) => ("prompt_picker", None),
        LaunchDecision::AttachAll(_) => ("attach_all", None),
        LaunchDecision::CannotLaunchAttachOnly => ("cannot_launch_attach_only", None),
        LaunchDecision::InFlightDeduplicated { launch_token } => {
            ("in_flight_deduplicated", Some(launch_token))
        }
    };

    let render_str = match render {
        crate::cli::RenderSinkChoice::Headless => "headless",
        crate::cli::RenderSinkChoice::MacOsWindow => "macos-window",
        crate::cli::RenderSinkChoice::LinuxWindow => "linux-window",
        crate::cli::RenderSinkChoice::StdioPipe => "stdio-pipe",
    };

    match format {
        OutputFormat::Json => {
            let mut out = String::new();
            out.push_str("{\n");
            let _ = writeln!(out, "  \"schema_version\": {SCHEMA_VERSION},");
            let _ = writeln!(out, "  \"target\": {},", json_quote(target));
            let _ = writeln!(out, "  \"app_id\": {},", json_quote(app_id));
            let _ = writeln!(out, "  \"policy\": {},", json_quote(policy_choice.as_str()));
            let _ = writeln!(out, "  \"decision\": {},", json_quote(decision_str));
            match launch_token {
                Some(tok) => {
                    let _ = writeln!(out, "  \"launch_token\": {tok},");
                }
                None => out.push_str("  \"launch_token\": null,\n"),
            }
            let _ = writeln!(out, "  \"render\": {},", json_quote(render_str));
            let _ = writeln!(out, "  \"lang\": {},", json_quote(lang.as_str()));
            let _ = writeln!(
                out,
                "  \"input_mode\": {},",
                json_quote(input_mode.as_str())
            );
            match project_id {
                Some(pid) => {
                    let _ = writeln!(out, "  \"project_id\": {},", json_quote(pid));
                }
                None => out.push_str("  \"project_id\": null,\n"),
            }
            let _ = writeln!(out, "  \"allow_loopback\": {allow_loopback},");
            let _ = writeln!(out, "  \"portable\": {portable},");
            let _ = writeln!(out, "  \"authorized\": {authorized},");
            out.push_str("  \"capabilities\": ");
            write_capabilities_object_json(&mut out, &matrix, "  ");
            out.push_str("\n}\n");
            Ok(out)
        }
        OutputFormat::Text => Ok(format!(
            "Launch plan for `{}` on `{}`: decision={} policy={} render={} authorized={}\n",
            sanitize_text(app_id),
            sanitize_text(target),
            decision_str,
            policy_choice.as_str(),
            render_str,
            authorized
        )),
    }
}

fn evaluate_device_access_check(
    trust: &FileTrustStore,
    policy_store: &FileAccessPolicyStore,
    device_id: &str,
    kind: AccessCheckKind,
    app_id: Option<&str>,
) -> Result<AuthorizedSessionV2, String> {
    let Some(device) = trust.get_by_id(device_id) else {
        return Err(format!("unknown paired device `{device_id}`"));
    };
    policy_store
        .authorize_session_v2(
            trust,
            &device.fingerprint,
            kind.to_requested_session_kind(),
            app_id,
            unix_now_secs(),
        )
        .map_err(|err| err.to_string())
}

fn resolve_effective_config_dir(explicit: Option<&Path>) -> Result<PathBuf, M2Error> {
    match explicit {
        Some(path) => Ok(path.to_path_buf()),
        None => Ok(default_config_dir()?),
    }
}

fn resolve_catalog_host_identity(config_dir: &Path, target: Option<&str>) -> (String, String) {
    if let Some(t) = target {
        let trust_path = config_dir.join(TRUST_STORE_FILE);
        if let Ok(trust) = FileTrustStore::open(&trust_path) {
            if let Some(dev) = trust
                .get_by_id(t)
                .or_else(|| trust.list_all().into_iter().find(|d| d.name == t))
            {
                return (dev.device_id.clone(), dev.name.clone());
            }
        }
        return (t.to_string(), t.to_string());
    }
    if let Ok(Some(identity)) = load_existing_identity(config_dir) {
        return (identity.device_id, identity.device_name);
    }
    let host_name = std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "local-host".to_string());
    ("local".to_string(), host_name)
}

const fn default_role_for_preset(preset: PermissionPreset) -> Role {
    match preset {
        PermissionPreset::MyDevices => Role::Owner,
        PermissionPreset::DesktopOnly
        | PermissionPreset::AppsOnly
        | PermissionPreset::ViewOnly
        | PermissionPreset::Custom => Role::User,
        PermissionPreset::SelectedApps => Role::Guest,
    }
}

const fn default_collection_for_preset(preset: PermissionPreset) -> DeviceCollectionKind {
    match preset {
        PermissionPreset::SelectedApps => DeviceCollectionKind::SharedWithMe,
        PermissionPreset::MyDevices
        | PermissionPreset::DesktopOnly
        | PermissionPreset::AppsOnly
        | PermissionPreset::ViewOnly
        | PermissionPreset::Custom => DeviceCollectionKind::MyDevices,
    }
}

const fn os_family_short_str(os_family: HostOsFamily) -> &'static str {
    match os_family {
        HostOsFamily::MacOs => "macos",
        HostOsFamily::LinuxWayland => "linux",
        HostOsFamily::WindowsPlanned => "windows",
    }
}

const fn os_family_full_str(os_family: HostOsFamily) -> &'static str {
    match os_family {
        HostOsFamily::MacOs => "macos",
        HostOsFamily::LinuxWayland => "linux-wayland",
        HostOsFamily::WindowsPlanned => "windows-planned",
    }
}

const fn ownership_mode_str(mode: SessionOwnershipMode) -> &'static str {
    match mode {
        SessionOwnershipMode::Independent => "independent",
        SessionOwnershipMode::SharedMirror => "shared-mirror",
        SessionOwnershipMode::Unsupported => "unsupported",
    }
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn write_catalog_entry_json(out: &mut String, entry: &AppEntry, host_name: &str, os_kind: &str) {
    out.push_str("    {\n");
    let _ = writeln!(out, "      \"app_id\": {},", json_quote(&entry.app_id));
    let _ = writeln!(out, "      \"name\": {},", json_quote(&entry.name));
    let _ = writeln!(
        out,
        "      \"host_device_id\": {},",
        json_quote(&entry.host_device_id)
    );
    let _ = writeln!(out, "      \"host_name\": {},", json_quote(host_name));
    let _ = writeln!(out, "      \"os_kind\": {},", json_quote(os_kind));
    let _ = writeln!(out, "      \"pinned\": {},", entry.pinned);
    out.push_str("      \"running\": false,\n");
    out.push_str("      \"recent\": false,\n");
    let _ = writeln!(out, "      \"hidden\": {},", entry.hidden);
    let _ = writeln!(out, "      \"manual\": {},", entry.manual);
    match entry.group.as_deref() {
        Some(group) => {
            let _ = writeln!(out, "      \"group_ids\": [{}],", json_quote(group));
        }
        None => out.push_str("      \"group_ids\": [],\n"),
    }
    out.push_str("      \"launch_policy\": \"allowed\",\n");
    out.push_str("      \"pin_order\": null\n");
    out.push_str("    }");
}

fn write_capability_support_json(out: &mut String, support: &CapabilitySupport) {
    match support {
        CapabilitySupport::Supported => {
            out.push_str("{\"status\": \"supported\"}");
        }
        CapabilitySupport::OptionalHelper { name } => {
            let _ = write!(
                out,
                "{{\"status\": \"optional_helper\", \"helper\": {}}}",
                json_quote(name)
            );
        }
        CapabilitySupport::Limited {
            reason_en,
            reason_pl,
        } => {
            let _ = write!(
                out,
                "{{\"status\": \"limited\", \"reason_en\": {}, \"reason_pl\": {}}}",
                json_quote(reason_en),
                json_quote(reason_pl)
            );
        }
    }
}

fn write_capabilities_object_json(out: &mut String, matrix: &HostCapabilityMatrix, indent: &str) {
    let inner = format!("{indent}  ");
    out.push_str("{\n");
    let _ = writeln!(
        out,
        "{inner}\"os_family\": {},",
        json_quote(os_family_full_str(matrix.os_family))
    );
    let _ = writeln!(
        out,
        "{inner}\"os_version\": {},",
        json_quote(&matrix.os_version.to_string())
    );
    let _ = writeln!(
        out,
        "{inner}\"apps_host_supported\": {},",
        matrix.apps_host_supported()
    );
    let _ = writeln!(
        out,
        "{inner}\"desktop_host_supported\": {},",
        matrix.desktop_host_supported()
    );
    let _ = writeln!(
        out,
        "{inner}\"default_session_ownership\": {},",
        json_quote(ownership_mode_str(matrix.default_session_ownership()))
    );

    let fields: [(&str, &CapabilitySupport); 19] = [
        ("window_capture", &matrix.window_capture),
        ("shared_seat_input", &matrix.shared_seat_input),
        ("isolated_seat_input", &matrix.isolated_seat_input),
        (
            "per_monitor_fractional_scale",
            &matrix.per_monitor_fractional_scale,
        ),
        ("normalized_transfer_path", &matrix.normalized_transfer_path),
        (
            "existing_window_enumerate",
            &matrix.existing_window_enumerate,
        ),
        ("existing_window_move", &matrix.existing_window_move),
        ("existing_window_resize", &matrix.existing_window_resize),
        ("independent_sessions", &matrix.independent_sessions),
        ("isolated_clipboard", &matrix.isolated_clipboard),
        ("per_window_dock_identity", &matrix.per_window_dock_identity),
        ("app_audio_capture", &matrix.app_audio_capture),
        ("virtual_mic", &matrix.virtual_mic),
        ("virtual_camera", &matrix.virtual_camera),
        ("virtual_gamepad", &matrix.virtual_gamepad),
        ("usb_forwarding", &matrix.usb_forwarding),
        ("remote_notifications", &matrix.remote_notifications),
        ("remote_unlock", &matrix.remote_unlock),
        ("shared_folder_mount", &matrix.shared_folder_mount),
    ];

    for (idx, (key, support)) in fields.iter().enumerate() {
        let _ = write!(out, "{inner}\"{key}\": ");
        write_capability_support_json(out, support);
        if idx + 1 < fields.len() {
            out.push(',');
        }
        out.push('\n');
    }
    let _ = write!(out, "{indent}}}");
}

fn render_capabilities(matrix: &HostCapabilityMatrix, format: OutputFormat) -> String {
    match format {
        OutputFormat::Json => {
            let mut out = String::new();
            out.push_str("{\n");
            let _ = writeln!(out, "  \"schema_version\": {SCHEMA_VERSION},");
            let _ = writeln!(
                out,
                "  \"os_family\": {},",
                json_quote(os_family_full_str(matrix.os_family))
            );
            let _ = writeln!(
                out,
                "  \"os_version\": {},",
                json_quote(&matrix.os_version.to_string())
            );
            let _ = writeln!(
                out,
                "  \"apps_host_supported\": {},",
                matrix.apps_host_supported()
            );
            let _ = writeln!(
                out,
                "  \"desktop_host_supported\": {},",
                matrix.desktop_host_supported()
            );
            let _ = writeln!(
                out,
                "  \"default_session_ownership\": {},",
                json_quote(ownership_mode_str(matrix.default_session_ownership()))
            );
            out.push_str("  \"capabilities\": ");
            write_capabilities_object_json(&mut out, matrix, "  ");
            out.push_str("\n}\n");
            out
        }
        OutputFormat::Text => format!(
            "Quickmote Host Capabilities\n  os_family: {}\n  os_version: {}\n  desktop_host_supported: {}\n  apps_host_supported: {}\n  default_session_ownership: {}\n",
            os_family_full_str(matrix.os_family),
            matrix.os_version,
            matrix.desktop_host_supported(),
            matrix.apps_host_supported(),
            ownership_mode_str(matrix.default_session_ownership()),
        ),
    }
}

fn render_lock_state(state: HostLockState, format: OutputFormat) -> String {
    let label = lock_state_as_str(state);
    let redact = HostLockStateMonitor::should_redact_frames(state);
    match format {
        OutputFormat::Json => format!(
            "{{\n  \"schema_version\": {SCHEMA_VERSION},\n  \"lock_state\": {},\n  \"should_redact_frames\": {redact}\n}}\n",
            json_quote(label)
        ),
        OutputFormat::Text => format!("{label}\n"),
    }
}

fn render_workspaces(store: &WorkspaceStore, format: OutputFormat) -> String {
    let list = store.list();
    match format {
        OutputFormat::Json => {
            let mut out = String::new();
            out.push_str("{\n");
            let _ = writeln!(out, "  \"schema_version\": {SCHEMA_VERSION},");
            if list.is_empty() {
                out.push_str("  \"workspaces\": []\n");
            } else {
                out.push_str("  \"workspaces\": [\n");
                for (w_idx, ws) in list.iter().enumerate() {
                    out.push_str("    {\n");
                    let _ = writeln!(
                        out,
                        "      \"workspace_id\": {},",
                        json_quote(&ws.workspace_id)
                    );
                    let _ = writeln!(out, "      \"name\": {},", json_quote(&ws.name));
                    let _ = writeln!(
                        out,
                        "      \"suppress_preflight_warning\": {},",
                        ws.suppress_preflight_warning
                    );
                    if ws.intents.is_empty() {
                        out.push_str("      \"intents\": []\n");
                    } else {
                        out.push_str("      \"intents\": [\n");
                        for (i_idx, intent) in ws.intents.iter().enumerate() {
                            out.push_str("        {\n");
                            let _ = writeln!(
                                out,
                                "          \"intent_id\": {},",
                                json_quote(&intent.intent_id)
                            );
                            let _ = writeln!(
                                out,
                                "          \"host_device_id\": {},",
                                json_quote(&intent.host_device_id)
                            );
                            let _ = writeln!(
                                out,
                                "          \"app_id\": {},",
                                json_quote(&intent.app_id)
                            );
                            match intent.project_shortcut_id.as_deref() {
                                Some(pid) => {
                                    let _ = writeln!(
                                        out,
                                        "          \"project_shortcut_id\": {},",
                                        json_quote(pid)
                                    );
                                }
                                None => {
                                    out.push_str("          \"project_shortcut_id\": null,\n");
                                }
                            }
                            match intent.profile_name.as_deref() {
                                Some(prof) => {
                                    let _ = writeln!(
                                        out,
                                        "          \"profile_name\": {},",
                                        json_quote(prof)
                                    );
                                }
                                None => out.push_str("          \"profile_name\": null,\n"),
                            }
                            let _ = writeln!(
                                out,
                                "          \"device_unavailable_placeholder\": {}",
                                intent.device_unavailable_placeholder
                            );
                            out.push_str("        }");
                            if i_idx + 1 < ws.intents.len() {
                                out.push(',');
                            }
                            out.push('\n');
                        }
                        out.push_str("      ]\n");
                    }
                    out.push_str("    }");
                    if w_idx + 1 < list.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                out.push_str("  ]\n");
            }
            out.push_str("}\n");
            out
        }
        OutputFormat::Text => {
            let mut out = String::new();
            let _ = writeln!(out, "Quickmote Workspaces ({})", list.len());
            for ws in list {
                let _ = writeln!(
                    out,
                    "  - {} ({}) [intents={}]",
                    sanitize_text(&ws.name),
                    sanitize_text(&ws.workspace_id),
                    ws.intents.len()
                );
            }
            out
        }
    }
}

fn write_string_array_json(out: &mut String, items: &[String]) {
    out.push('[');
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        out.push_str(&json_quote(item));
    }
    out.push(']');
}

fn render_access_list(
    trust: &FileTrustStore,
    policy_store: &FileAccessPolicyStore,
    filter_device_id: Option<&str>,
    generation: u64,
    format: OutputFormat,
) -> String {
    let policies: Vec<&PeerAccessPolicy> = policy_store
        .list_policies()
        .into_iter()
        .filter(|p| filter_device_id.is_none_or(|id| p.device_id == id))
        .collect();

    match format {
        OutputFormat::Json => {
            let mut out = String::new();
            out.push_str("{\n");
            let _ = writeln!(out, "  \"schema_version\": {SCHEMA_VERSION},");
            let _ = writeln!(out, "  \"policy_generation\": {generation},");
            if policies.is_empty() {
                out.push_str("  \"policies\": []\n");
            } else {
                out.push_str("  \"policies\": [\n");
                for (idx, policy) in policies.iter().enumerate() {
                    let legacy_perms = trust
                        .get_by_id(&policy.device_id)
                        .map_or_else(|| policy.legacy_trust_permissions(), |d| d.permissions);
                    let caps: Vec<String> = policy
                        .capabilities
                        .names()
                        .into_iter()
                        .map(ToString::to_string)
                        .collect();
                    out.push_str("    {\n");
                    let _ = writeln!(
                        out,
                        "      \"device_id\": {},",
                        json_quote(&policy.device_id)
                    );
                    let _ = writeln!(
                        out,
                        "      \"preset\": {},",
                        json_quote(policy.preset.as_str())
                    );
                    let _ = writeln!(out, "      \"role\": {},", json_quote(policy.role.as_str()));
                    let _ = writeln!(
                        out,
                        "      \"collection\": {},",
                        json_quote(policy.collection.as_str())
                    );
                    out.push_str("      \"capabilities\": ");
                    write_string_array_json(&mut out, &caps);
                    out.push_str(",\n");
                    out.push_str("      \"allowed_app_ids\": ");
                    write_string_array_json(&mut out, &policy.allowed_app_ids);
                    out.push_str(",\n");
                    let _ = writeln!(
                        out,
                        "      \"legacy_permissions_bits\": {},",
                        legacy_perms.bits()
                    );
                    let _ = writeln!(
                        out,
                        "      \"legacy_permissions\": {},",
                        json_quote(&legacy_perms.to_string())
                    );
                    let _ = writeln!(out, "      \"blocked\": {},", policy.blocked);
                    let _ = writeln!(out, "      \"revoked\": {}", policy.revoked);
                    out.push_str("    }");
                    if idx + 1 < policies.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                out.push_str("  ]\n");
            }
            out.push_str("}\n");
            out
        }
        OutputFormat::Text => {
            let mut out = String::new();
            let _ = writeln!(
                out,
                "Quickmote Access Policies ({}, generation={generation})",
                policies.len()
            );
            for policy in policies {
                let _ = writeln!(
                    out,
                    "  - {} | preset={} | role={} | blocked={} | revoked={}",
                    sanitize_text(&policy.device_id),
                    policy.preset.as_str(),
                    policy.role.as_str(),
                    policy.blocked,
                    policy.revoked
                );
            }
            out
        }
    }
}

fn render_policy_mutation(
    action: &str,
    policy: &PeerAccessPolicy,
    legacy_perms: DevicePermissions,
    generation: u64,
    format: OutputFormat,
) -> String {
    let caps: Vec<String> = policy
        .capabilities
        .names()
        .into_iter()
        .map(ToString::to_string)
        .collect();
    match format {
        OutputFormat::Json => {
            let mut out = String::new();
            out.push_str("{\n");
            let _ = writeln!(out, "  \"schema_version\": {SCHEMA_VERSION},");
            let _ = writeln!(out, "  \"action\": {},", json_quote(action));
            let _ = writeln!(out, "  \"device_id\": {},", json_quote(&policy.device_id));
            let _ = writeln!(
                out,
                "  \"preset\": {},",
                json_quote(policy.preset.as_str())
            );
            let _ = writeln!(out, "  \"role\": {},", json_quote(policy.role.as_str()));
            out.push_str("  \"capabilities\": ");
            write_string_array_json(&mut out, &caps);
            out.push_str(",\n");
            out.push_str("  \"allowed_app_ids\": ");
            write_string_array_json(&mut out, &policy.allowed_app_ids);
            out.push_str(",\n");
            let _ = writeln!(
                out,
                "  \"legacy_permissions_bits\": {},",
                legacy_perms.bits()
            );
            let _ = writeln!(
                out,
                "  \"legacy_permissions\": {},",
                json_quote(&legacy_perms.to_string())
            );
            let _ = writeln!(out, "  \"blocked\": {},", policy.blocked);
            let _ = writeln!(out, "  \"revoked\": {},", policy.revoked);
            let _ = writeln!(out, "  \"policy_generation\": {generation}");
            out.push_str("}\n");
            out
        }
        OutputFormat::Text => format!(
            "Access policy updated [action={}, device={}, preset={}, role={}, legacy_bits={}, blocked={}, revoked={}, gen={}]\n",
            action,
            sanitize_text(&policy.device_id),
            policy.preset.as_str(),
            policy.role.as_str(),
            legacy_perms.bits(),
            policy.blocked,
            policy.revoked,
            generation
        ),
    }
}

fn render_access_check(
    device_id: &str,
    kind: AccessCheckKind,
    app_id: Option<&str>,
    result: &Result<AuthorizedSessionV2, String>,
    format: OutputFormat,
) -> String {
    match format {
        OutputFormat::Json => {
            let mut out = String::new();
            out.push_str("{\n");
            let _ = writeln!(out, "  \"schema_version\": {SCHEMA_VERSION},");
            let _ = writeln!(out, "  \"device_id\": {},", json_quote(device_id));
            let _ = writeln!(out, "  \"kind\": {},", json_quote(kind.as_str()));
            match app_id {
                Some(app) => {
                    let _ = writeln!(out, "  \"app_id\": {},", json_quote(app));
                }
                None => out.push_str("  \"app_id\": null,\n"),
            }
            match result {
                Ok(auth) => {
                    let caps: Vec<String> = auth
                        .effective_capabilities
                        .names()
                        .into_iter()
                        .map(ToString::to_string)
                        .collect();
                    out.push_str("  \"allowed\": true,\n");
                    out.push_str("  \"reason\": null,\n");
                    let _ = writeln!(out, "  \"legacy_fallback\": {},", auth.legacy_fallback);
                    out.push_str("  \"effective_capabilities\": ");
                    write_string_array_json(&mut out, &caps);
                    out.push('\n');
                }
                Err(reason) => {
                    out.push_str("  \"allowed\": false,\n");
                    let _ = writeln!(out, "  \"reason\": {},", json_quote(reason));
                    out.push_str("  \"legacy_fallback\": false,\n");
                    out.push_str("  \"effective_capabilities\": []\n");
                }
            }
            out.push_str("}\n");
            out
        }
        OutputFormat::Text => match result {
            Ok(_) => format!(
                "ALLOW device={} kind={} app={}\n",
                sanitize_text(device_id),
                kind.as_str(),
                app_id.map_or_else(|| "-".to_string(), sanitize_text)
            ),
            Err(reason) => format!(
                "DENY device={} kind={} app={} reason={}\n",
                sanitize_text(device_id),
                kind.as_str(),
                app_id.map_or_else(|| "-".to_string(), sanitize_text),
                sanitize_text(reason)
            ),
        },
    }
}

fn render_revocation_summary(
    action: &str,
    target_id: &str,
    revoked_device_ids: &[String],
    generation: u64,
    format: OutputFormat,
) -> String {
    match format {
        OutputFormat::Json => {
            let mut out = String::new();
            out.push_str("{\n");
            let _ = writeln!(out, "  \"schema_version\": {SCHEMA_VERSION},");
            let _ = writeln!(out, "  \"action\": {},", json_quote(action));
            let _ = writeln!(out, "  \"target_id\": {},", json_quote(target_id));
            out.push_str("  \"revoked_device_ids\": ");
            write_string_array_json(&mut out, revoked_device_ids);
            out.push_str(",\n");
            let _ = writeln!(out, "  \"policy_generation\": {generation}");
            out.push_str("}\n");
            out
        }
        OutputFormat::Text => format!(
            "Access revoked [action={}, target={}, devices={}, gen={}]\n",
            action,
            sanitize_text(target_id),
            revoked_device_ids.len(),
            generation
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::parse_desktop_exec_argv;

    #[test]
    fn parse_desktop_exec_argv_strips_flatpak_file_forwarding_markers() {
        let exec = "/usr/bin/flatpak run --branch=stable --arch=x86_64 --command=launch-script.sh --file-forwarding app.zen_browser.zen @@u %u @@";
        assert_eq!(
            parse_desktop_exec_argv(exec),
            vec![
                "/usr/bin/flatpak",
                "run",
                "--branch=stable",
                "--arch=x86_64",
                "--command=launch-script.sh",
                "app.zen_browser.zen",
            ]
        );
    }
}
