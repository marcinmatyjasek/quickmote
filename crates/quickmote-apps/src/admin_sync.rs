//! Instant host-side revocation cutoff (`< 100 ms`), Selected-Apps guest boundary enforcement,
//! ordered trust cleanup, metadata-only session administration, and Desktop-gated P2P preference sync.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write as _;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Instant;

use crate::contracts::{HostCapabilityMatrix, HostOsFamily, LocalizedMessage};

/// Administrative revocation action executed on the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RevocationAction {
    /// Terminate active streams and sessions immediately without unpairing.
    Disconnect,
    /// Terminate immediately and block future connections.
    Block,
    /// Terminate immediately and remove device/person pairing trust.
    Unpair,
}

/// Scope of a revocation command.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RevocationScope {
    /// Affects only one viewer device.
    SingleDevice {
        /// Target device identifier.
        device_id: String,
    },
    /// Affects every device belonging to a person/owner.
    PersonWide {
        /// Target person/owner identifier.
        owner_id: String,
    },
}

/// Active session handle tracked by [`LiveRevocationCoordinator`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveSessionBinding {
    /// Session identifier.
    pub session_id: String,
    /// Owner/person identifier.
    pub owner_id: String,
    /// Viewer device identifier.
    pub device_id: String,
    /// Whether this session is currently active (`false` once cut off).
    pub active: bool,
}

/// Signal delivery target for sub-100ms host-side cutoff notifications.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CutoffSignalChannel {
    /// Atomic generation counter file written on revocation.
    GenerationFile(PathBuf),
    /// Unix domain socket receiving a one-line generation signal on revocation.
    #[cfg(unix)]
    UnixSocket(PathBuf),
}

/// Result of executing a live revocation command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevocationReceipt {
    /// Action performed.
    pub action: RevocationAction,
    /// Monotonic cutoff generation written to signal channels.
    pub generation: u64,
    /// Session IDs terminated immediately.
    pub terminated_sessions: Vec<String>,
    /// Elapsed wall-clock duration in microseconds.
    pub elapsed_us: u128,
}

/// Instant host-side cutoff registry guaranteeing `< 100 ms` termination of all matching
/// sessions and streams across single-device or person-wide scopes.
#[derive(Debug, Clone, Default)]
pub struct LiveRevocationCoordinator {
    generation: u64,
    sessions: BTreeMap<String, LiveSessionBinding>,
    blocked_devices: BTreeSet<String>,
    blocked_owners: BTreeSet<String>,
    signal_channels: Vec<CutoffSignalChannel>,
}

impl LiveRevocationCoordinator {
    /// Creates a new [`LiveRevocationCoordinator`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a notification channel (generation file or Unix domain socket).
    pub fn add_signal_channel(&mut self, channel: CutoffSignalChannel) {
        self.signal_channels.push(channel);
    }

    /// Registers an active session binding.
    pub fn register_session(&mut self, binding: LiveSessionBinding) {
        self.sessions.insert(binding.session_id.clone(), binding);
    }

    /// Returns the current monotonic cutoff generation.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns `true` if `device_id` or `owner_id` is currently blocked or unpaired.
    #[must_use]
    pub fn is_revoked(&self, owner_id: &str, device_id: &str) -> bool {
        self.blocked_owners.contains(owner_id) || self.blocked_devices.contains(device_id)
    }

    /// Executes an immediate cutoff for `scope`, terminating all matching sessions and
    /// emitting generation signals on all configured channels.
    pub fn revoke(
        &mut self,
        action: RevocationAction,
        scope: &RevocationScope,
    ) -> RevocationReceipt {
        let start = Instant::now();
        self.generation = self.generation.saturating_add(1);

        if matches!(action, RevocationAction::Block | RevocationAction::Unpair) {
            match scope {
                RevocationScope::SingleDevice { device_id } => {
                    self.blocked_devices.insert(device_id.clone());
                }
                RevocationScope::PersonWide { owner_id } => {
                    self.blocked_owners.insert(owner_id.clone());
                }
            }
        }

        let mut terminated_sessions = Vec::new();
        for binding in self.sessions.values_mut() {
            let matches = match scope {
                RevocationScope::SingleDevice { device_id } => binding.device_id == *device_id,
                RevocationScope::PersonWide { owner_id } => binding.owner_id == *owner_id,
            };
            if matches && binding.active {
                binding.active = false;
                terminated_sessions.push(binding.session_id.clone());
            }
        }

        self.emit_signals(self.generation);

        RevocationReceipt {
            action,
            generation: self.generation,
            terminated_sessions,
            elapsed_us: start.elapsed().as_micros(),
        }
    }

    /// Returns `true` when `session_id` is still active.
    #[must_use]
    pub fn is_session_active(&self, session_id: &str) -> bool {
        self.sessions.get(session_id).is_some_and(|s| s.active)
    }

    fn emit_signals(&self, generation: u64) {
        let payload = format!("cutoff-gen:{generation}\n");
        for channel in &self.signal_channels {
            match channel {
                CutoffSignalChannel::GenerationFile(path) => {
                    let _ = fs::write(path, payload.as_bytes());
                }
                #[cfg(unix)]
                CutoffSignalChannel::UnixSocket(path) => {
                    if let Ok(mut stream) = UnixStream::connect(path) {
                        let _ = stream.write_all(payload.as_bytes());
                        let _ = stream.flush();
                    }
                }
            }
        }
    }
}

/// Decision returned by [`GuestBoundaryEnforcer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuestSharingDecision {
    /// Selected-Apps guest sharing is allowed inside a verified independent session.
    AllowedIsolated {
        /// Explicitly allowlisted application IDs visible to the guest.
        allowed_app_ids: BTreeSet<String>,
    },
    /// Cleanly refused because the host lacks independent-session isolation (e.g. macOS Aqua).
    RefusedLimitedHost(LocalizedMessage),
    /// Requested application is outside the guest's Selected-Apps allowlist.
    RefusedAppOutsideBoundary(String),
}

/// Enforces Selected-Apps guest isolation strictly on hosts with verified independent
/// graphical sessions (`UbuntuNestedWayland`), refusing restricted guest sharing cleanly
/// on macOS shared Aqua sessions without ever exposing desktop or sibling processes.
#[derive(Debug, Clone)]
pub struct GuestBoundaryEnforcer {
    capabilities: HostCapabilityMatrix,
    allowed_app_ids: BTreeSet<String>,
}

impl GuestBoundaryEnforcer {
    /// Creates a new [`GuestBoundaryEnforcer`] for the given host and Selected-Apps allowlist.
    #[must_use]
    pub fn new(capabilities: HostCapabilityMatrix, allowed_app_ids: BTreeSet<String>) -> Self {
        Self {
            capabilities,
            allowed_app_ids,
        }
    }

    /// Evaluates whether a restricted Selected-Apps guest session may launch or access `app_id`.
    #[must_use]
    pub fn evaluate_guest_access(&self, app_id: &str) -> GuestSharingDecision {
        let has_verified_isolation = self.capabilities.os_family == HostOsFamily::LinuxWayland
            && self.capabilities.independent_sessions.is_supported()
            && self.capabilities.isolated_seat_input.is_supported();

        if !has_verified_isolation {
            return GuestSharingDecision::RefusedLimitedHost(LocalizedMessage::new(
                "Selected-Apps guest sharing requires verified independent session isolation and is unavailable on shared Aqua sessions.",
                "Udostępnianie wybranych aplikacji gościom wymaga zweryfikowanej izolacji sesji i jest niedostępne na współdzielonej sesji Aqua.",
            ));
        }

        if !self.allowed_app_ids.contains(app_id) {
            return GuestSharingDecision::RefusedAppOutsideBoundary(app_id.to_string());
        }

        GuestSharingDecision::AllowedIsolated {
            allowed_app_ids: self.allowed_app_ids.clone(),
        }
    }
}

/// Ordered step recorded by [`TrustCleanupCoordinator::execute_cleanup`] during trust revocation cleanup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CleanupStep {
    /// Step 1 (mandatory first step): connection grants revoked.
    GrantsRevoked {
        /// Target device or owner identifier.
        target_id: String,
    },
    /// Managed catalog entries and thumbnails purged.
    CatalogAndThumbnailsPurged {
        /// Count of entries purged.
        count: usize,
    },
    /// Published OS launcher shortcuts purged.
    ShortcutsPurged {
        /// Count of shortcuts purged.
        count: usize,
    },
    /// Shared folder mappings purged.
    SharedFoldersPurged {
        /// Count of shares purged.
        count: usize,
    },
    /// Temporary transfer staging artifacts purged.
    TempTransfersPurged {
        /// Count of temp transfers purged.
        count: usize,
    },
    /// Owner-authorized pending recovery copies preserved.
    RecoveryCopiesPreserved {
        /// Count of recovery copies preserved intact.
        count: usize,
    },
    /// Workspace unavailable placeholders preserved.
    WorkspacePlaceholdersPreserved {
        /// Count of placeholders preserved intact.
        count: usize,
    },
}

/// State snapshot mutated by [`TrustCleanupCoordinator`].
#[derive(Debug, Clone, Default)]
pub struct CleanupTargetState {
    /// Active connection grants (`grant_id`).
    pub active_grants: BTreeSet<String>,
    /// Managed catalog entries and thumbnail hashes.
    pub catalog_and_thumbnails: Vec<String>,
    /// Published shortcuts.
    pub published_shortcuts: Vec<String>,
    /// Shared folder mappings.
    pub shared_folder_mappings: Vec<String>,
    /// Temporary partial transfer files.
    pub temp_transfers: Vec<String>,
    /// Owner-authorized pending recovery copies (MUST be preserved).
    pub owner_pending_recovery_copies: Vec<String>,
    /// Workspace unavailable placeholders (MUST be preserved).
    pub workspace_placeholders: Vec<String>,
}

/// Enforces strict revocation-cleanup ordering: revokes connection grants FIRST, then purges
/// managed artifacts while preserving owner-authorized recovery copies and workspace placeholders.
#[derive(Debug, Clone, Default)]
pub struct TrustCleanupCoordinator;

impl TrustCleanupCoordinator {
    /// Creates a new [`TrustCleanupCoordinator`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Executes ordered trust cleanup for `target_id` and returns the ordered audit trail.
    pub fn execute_cleanup(
        &self,
        target_id: &str,
        state: &mut CleanupTargetState,
    ) -> Vec<CleanupStep> {
        let mut steps = Vec::new();

        // STEP 1: Revoke connection grants FIRST before purging any derived artifacts.
        state.active_grants.clear();
        steps.push(CleanupStep::GrantsRevoked {
            target_id: target_id.to_string(),
        });

        // STEP 2: Purge managed catalogs, thumbnails, shortcuts, shared folders, and temp transfers.
        let catalog_count = state.catalog_and_thumbnails.len();
        state.catalog_and_thumbnails.clear();
        steps.push(CleanupStep::CatalogAndThumbnailsPurged {
            count: catalog_count,
        });

        let shortcut_count = state.published_shortcuts.len();
        state.published_shortcuts.clear();
        steps.push(CleanupStep::ShortcutsPurged {
            count: shortcut_count,
        });

        let share_count = state.shared_folder_mappings.len();
        state.shared_folder_mappings.clear();
        steps.push(CleanupStep::SharedFoldersPurged { count: share_count });

        let temp_count = state.temp_transfers.len();
        state.temp_transfers.clear();
        steps.push(CleanupStep::TempTransfersPurged { count: temp_count });

        // STEP 3: Strictly preserve owner-authorized pending recovery copies & workspace placeholders.
        steps.push(CleanupStep::RecoveryCopiesPreserved {
            count: state.owner_pending_recovery_copies.len(),
        });
        steps.push(CleanupStep::WorkspacePlaceholdersPreserved {
            count: state.workspace_placeholders.len(),
        });

        steps
    }
}

/// Administrative lifecycle state for a session entry in [`SessionAdminRegistry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionAdminState {
    /// Session is active and streaming.
    Active,
    /// Session is detached and retained in background.
    Retained,
    /// Session is administratively suspended.
    Suspended,
    /// Session is terminated.
    Terminated,
}

/// Metadata-only session summary stored in [`SessionAdminRegistry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionAdminMetadata {
    /// Unique session identifier.
    pub session_id: String,
    /// Owner identifier.
    pub owner_id: String,
    /// Viewer device identifier.
    pub device_id: String,
    /// Session start timestamp (milliseconds).
    pub started_at_ms: u64,
    /// Optional expiration timestamp (milliseconds).
    pub expires_at_ms: Option<u64>,
    /// Current administrative state.
    pub state: SessionAdminState,
}

/// Strict enum of metadata-only activity event kinds (stores ZERO previews, text, paths,
/// keystrokes, or clipboard content).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActivityEventKind {
    /// Session created.
    SessionStarted,
    /// Session retained in background.
    SessionRetained,
    /// Session suspended.
    SessionSuspended,
    /// Session terminated.
    SessionTerminated,
}

/// Metadata-only private activity history entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActivityHistoryEntry {
    /// Monotonic event timestamp (milliseconds).
    pub timestamp_ms: u64,
    /// Event kind (no free-form text, previews, paths, keystrokes, or clipboard data).
    pub kind: ActivityEventKind,
}

/// Metadata-only registry of active/retained sessions with separate retain, suspend, and
/// terminate actions plus privacy-preserving activity history.
#[derive(Debug, Clone, Default)]
pub struct SessionAdminRegistry {
    sessions: BTreeMap<String, SessionAdminMetadata>,
    history: Vec<(String, ActivityHistoryEntry)>,
}

impl SessionAdminRegistry {
    /// Creates an empty [`SessionAdminRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a new active session metadata record.
    pub fn register(&mut self, meta: SessionAdminMetadata) {
        let id = meta.session_id.clone();
        let ts = meta.started_at_ms;
        self.sessions.insert(id.clone(), meta);
        self.history.push((
            id,
            ActivityHistoryEntry {
                timestamp_ms: ts,
                kind: ActivityEventKind::SessionStarted,
            },
        ));
    }

    /// Marks a session as retained until `expires_at_ms`.
    pub fn retain(&mut self, session_id: &str, expires_at_ms: u64, now_ms: u64) -> bool {
        if let Some(meta) = self.sessions.get_mut(session_id) {
            meta.state = SessionAdminState::Retained;
            meta.expires_at_ms = Some(expires_at_ms);
            self.history.push((
                session_id.to_string(),
                ActivityHistoryEntry {
                    timestamp_ms: now_ms,
                    kind: ActivityEventKind::SessionRetained,
                },
            ));
            true
        } else {
            false
        }
    }

    /// Suspends a session without terminating it.
    pub fn suspend(&mut self, session_id: &str, now_ms: u64) -> bool {
        if let Some(meta) = self.sessions.get_mut(session_id) {
            meta.state = SessionAdminState::Suspended;
            self.history.push((
                session_id.to_string(),
                ActivityHistoryEntry {
                    timestamp_ms: now_ms,
                    kind: ActivityEventKind::SessionSuspended,
                },
            ));
            true
        } else {
            false
        }
    }

    /// Terminates a session.
    pub fn terminate(&mut self, session_id: &str, now_ms: u64) -> bool {
        if let Some(meta) = self.sessions.get_mut(session_id) {
            meta.state = SessionAdminState::Terminated;
            self.history.push((
                session_id.to_string(),
                ActivityHistoryEntry {
                    timestamp_ms: now_ms,
                    kind: ActivityEventKind::SessionTerminated,
                },
            ));
            true
        } else {
            false
        }
    }

    /// Returns metadata for `session_id`.
    #[must_use]
    pub fn get(&self, session_id: &str) -> Option<&SessionAdminMetadata> {
        self.sessions.get(session_id)
    }

    /// Returns the metadata-only private activity history.
    #[must_use]
    pub fn history(&self) -> &[(String, ActivityHistoryEntry)] {
        &self.history
    }
}

/// Preference categories explicitly approved for P2P sync in Seamless Apps mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PreferenceCategory {
    /// Approved: custom application alias or icon preference.
    AliasOrIcon,
    /// Approved: application group assignment.
    Group,
    /// Approved: favorite/starred marker.
    Favorite,
    /// Approved: pinned app marker.
    PinnedApp,
    /// Approved: portable workspace launch intent.
    WorkspaceIntent,
    /// Approved: launch policy / profile preference.
    LaunchProfile,
    /// Forbidden from P2P sync: local monitor window layout.
    LocalLayout,
    /// Forbidden from P2P sync: local keyboard profile.
    KeyboardProfile,
    /// Forbidden from P2P sync: local quality or power setting.
    QualitySetting,
    /// Forbidden from P2P sync: pairing or trust decision.
    TrustDecision,
    /// Forbidden from P2P sync: private activity history.
    History,
}

impl PreferenceCategory {
    /// Returns `true` only for preference categories allowed to sync over P2P.
    #[must_use]
    pub const fn is_syncable(self) -> bool {
        matches!(
            self,
            Self::AliasOrIcon
                | Self::Group
                | Self::Favorite
                | Self::PinnedApp
                | Self::WorkspaceIntent
                | Self::LaunchProfile
        )
    }
}

/// Versioned preference record exchanged during P2P sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreferenceRecord {
    /// Category checked against the sync allowlist.
    pub category: PreferenceCategory,
    /// Stable preference key.
    pub key: String,
    /// Serialized preference value.
    pub value: String,
    /// Logical last-write-wins timestamp (milliseconds).
    pub updated_at_ms: u64,
    /// Originating peer device identifier (used as deterministic tie-breaker).
    pub origin_peer_id: String,
}

/// Errors produced by [`PeerPreferenceSync`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreferenceSyncError {
    /// P2P sync is strictly disabled in Desktop-only mode.
    DisabledInDesktopOnlyMode,
    /// Preference category is strictly excluded from P2P sync.
    CategoryNotSyncable,
    /// Originating peer has been revoked and cannot sync preferences.
    RevokedPeerRejected,
}

/// Desktop-mode-gated P2P preference synchronizer with allowlist filtering, deterministic
/// LWW conflict resolution, and revoked-peer rejection.
#[derive(Debug, Clone)]
pub struct PeerPreferenceSync {
    apps_mode_enabled: bool,
    revoked_peers: BTreeSet<String>,
    records: BTreeMap<(PreferenceCategory, String), PreferenceRecord>,
}

impl PeerPreferenceSync {
    /// Creates a new [`PeerPreferenceSync`] gated by `apps_mode_enabled`.
    #[must_use]
    pub fn new(apps_mode_enabled: bool) -> Self {
        Self {
            apps_mode_enabled,
            revoked_peers: BTreeSet::new(),
            records: BTreeMap::new(),
        }
    }

    /// Marks `peer_id` as revoked so all subsequent sync updates from it are rejected.
    pub fn revoke_peer(&mut self, peer_id: impl Into<String>) {
        self.revoked_peers.insert(peer_id.into());
    }

    /// Applies an incoming preference record with deterministic LWW conflict resolution
    /// (`updated_at_ms`, breaking ties lexicographically by `origin_peer_id`).
    ///
    /// Returns `Ok(true)` if the record won and updated local state, or `Ok(false)` if an
    /// existing record was newer.
    ///
    /// # Errors
    ///
    /// Returns [`PreferenceSyncError`] if Desktop-only mode is active, the category is
    /// non-syncable, or the peer is revoked.
    pub fn apply_remote_record(
        &mut self,
        record: PreferenceRecord,
    ) -> Result<bool, PreferenceSyncError> {
        if !self.apps_mode_enabled {
            return Err(PreferenceSyncError::DisabledInDesktopOnlyMode);
        }
        if !record.category.is_syncable() {
            return Err(PreferenceSyncError::CategoryNotSyncable);
        }
        if self.revoked_peers.contains(&record.origin_peer_id) {
            return Err(PreferenceSyncError::RevokedPeerRejected);
        }

        let map_key = (record.category, record.key.clone());
        let should_replace = match self.records.get(&map_key) {
            None => true,
            Some(existing) => {
                (record.updated_at_ms, record.origin_peer_id.as_str())
                    > (existing.updated_at_ms, existing.origin_peer_id.as_str())
            }
        };

        if should_replace {
            self.records.insert(map_key, record);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Retrieves a stored preference record.
    #[must_use]
    pub fn get(&self, category: PreferenceCategory, key: &str) -> Option<&PreferenceRecord> {
        self.records.get(&(category, key.to_string()))
    }

    /// Exports all syncable records (returns empty when Desktop-only mode is active).
    #[must_use]
    pub fn export_syncable(&self) -> Vec<PreferenceRecord> {
        if !self.apps_mode_enabled {
            return Vec::new();
        }
        self.records.values().cloned().collect()
    }
}
