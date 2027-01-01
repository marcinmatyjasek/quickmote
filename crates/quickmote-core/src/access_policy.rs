//! V2 access policy, fine-grained capabilities, people/roles, device collections, and
//! rollback-safe sidecar persistence (`access-policy.json`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs;
use std::path::{Path, PathBuf};

use quickmote_probe::sanitize::{parse_json, JsonValue};

use crate::error::MvpError;
use crate::identity::{json_escape, write_file_atomic_secure, DeviceFingerprint, FileLockGuard};
use crate::trust::{DevicePermissions, PairedDevice, TrustStore};

/// Current schema version for persisted `access-policy.json` sidecar files.
pub const ACCESS_POLICY_SCHEMA_VERSION: u32 = 1;

/// Fine-grained v2 access capability that can be granted to a paired peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AccessCapability {
    /// View the full remote desktop stream.
    DesktopView,
    /// Inject input events into the full remote desktop.
    DesktopControl,
    /// Browse the host's launchable application catalog.
    AppsCatalog,
    /// Launch applications remotely on the host.
    AppsLaunch,
    /// Attach to existing application windows on the host.
    AppsAttach,
    /// Mirror seamless application windows.
    AppsMirror,
    /// Send input events to mirrored application windows.
    AppsInput,
    /// Synchronize plain text clipboard content.
    ClipboardText,
    /// Synchronize image clipboard content.
    ClipboardImage,
    /// Synchronize file references via clipboard.
    ClipboardFiles,
    /// Transfer files to and from the host.
    FileTransfer,
    /// Read-only access to explicitly shared host folders.
    SharedFoldersRo,
    /// Read-write access to explicitly shared host folders.
    SharedFoldersRw,
    /// Receive per-application audio streams.
    AudioApp,
    /// Receive full host desktop audio.
    AudioHost,
    /// Forward client microphone input to the host.
    Microphone,
    /// Forward client camera stream to the host.
    Camera,
    /// Forward print jobs to client printers.
    Printer,
    /// Forward pen/stylus/tablet input events.
    Tablet,
    /// Forward USB devices to the host.
    Usb,
    /// Forward game controller input to the host.
    Controller,
    /// Mirror host notifications to the client.
    Notifications,
    /// Perform remote host unlock / authentication flows.
    RemoteAuth,
    /// Wake the host remotely (for example via Wake-on-LAN).
    Wake,
    /// Administer and terminate other remote sessions on the host.
    AdminSessions,
}

impl AccessCapability {
    /// All defined v2 [`AccessCapability`] variants in canonical order.
    pub const ALL: &'static [Self] = &[
        Self::DesktopView,
        Self::DesktopControl,
        Self::AppsCatalog,
        Self::AppsLaunch,
        Self::AppsAttach,
        Self::AppsMirror,
        Self::AppsInput,
        Self::ClipboardText,
        Self::ClipboardImage,
        Self::ClipboardFiles,
        Self::FileTransfer,
        Self::SharedFoldersRo,
        Self::SharedFoldersRw,
        Self::AudioApp,
        Self::AudioHost,
        Self::Microphone,
        Self::Camera,
        Self::Printer,
        Self::Tablet,
        Self::Usb,
        Self::Controller,
        Self::Notifications,
        Self::RemoteAuth,
        Self::Wake,
        Self::AdminSessions,
    ];

    /// Returns the canonical snake_case string identifier for this capability.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DesktopView => "desktop_view",
            Self::DesktopControl => "desktop_control",
            Self::AppsCatalog => "apps_catalog",
            Self::AppsLaunch => "apps_launch",
            Self::AppsAttach => "apps_attach",
            Self::AppsMirror => "apps_mirror",
            Self::AppsInput => "apps_input",
            Self::ClipboardText => "clipboard_text",
            Self::ClipboardImage => "clipboard_image",
            Self::ClipboardFiles => "clipboard_files",
            Self::FileTransfer => "file_transfer",
            Self::SharedFoldersRo => "shared_folders_ro",
            Self::SharedFoldersRw => "shared_folders_rw",
            Self::AudioApp => "audio_app",
            Self::AudioHost => "audio_host",
            Self::Microphone => "microphone",
            Self::Camera => "camera",
            Self::Printer => "printer",
            Self::Tablet => "tablet",
            Self::Usb => "usb",
            Self::Controller => "controller",
            Self::Notifications => "notifications",
            Self::RemoteAuth => "remote_auth",
            Self::Wake => "wake",
            Self::AdminSessions => "admin_sessions",
        }
    }

    /// Parses a capability identifier (case-insensitive, accepting underscores or hyphens).
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::InvalidInput`] if `raw` does not match a known capability.
    pub fn parse(raw: &str) -> Result<Self, MvpError> {
        let normalized = raw.trim().to_ascii_lowercase().replace('-', "_");
        match normalized.as_str() {
            "desktop_view" => Ok(Self::DesktopView),
            "desktop_control" => Ok(Self::DesktopControl),
            "apps_catalog" => Ok(Self::AppsCatalog),
            "apps_launch" => Ok(Self::AppsLaunch),
            "apps_attach" => Ok(Self::AppsAttach),
            "apps_mirror" => Ok(Self::AppsMirror),
            "apps_input" => Ok(Self::AppsInput),
            "clipboard_text" => Ok(Self::ClipboardText),
            "clipboard_image" => Ok(Self::ClipboardImage),
            "clipboard_files" => Ok(Self::ClipboardFiles),
            "file_transfer" => Ok(Self::FileTransfer),
            "shared_folders_ro" => Ok(Self::SharedFoldersRo),
            "shared_folders_rw" => Ok(Self::SharedFoldersRw),
            "audio_app" => Ok(Self::AudioApp),
            "audio_host" => Ok(Self::AudioHost),
            "microphone" => Ok(Self::Microphone),
            "camera" => Ok(Self::Camera),
            "printer" => Ok(Self::Printer),
            "tablet" => Ok(Self::Tablet),
            "usb" => Ok(Self::Usb),
            "controller" => Ok(Self::Controller),
            "notifications" => Ok(Self::Notifications),
            "remote_auth" => Ok(Self::RemoteAuth),
            "wake" => Ok(Self::Wake),
            "admin_sessions" => Ok(Self::AdminSessions),
            other => Err(MvpError::InvalidInput(format!(
                "unknown access capability `{other}`"
            ))),
        }
    }
}

impl fmt::Display for AccessCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Ordered set of [`AccessCapability`] grants without fixed bit-width limits.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AccessCapabilities {
    inner: BTreeSet<AccessCapability>,
}

impl AccessCapabilities {
    /// Creates an empty capability set.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Creates a capability set containing every defined [`AccessCapability`].
    #[must_use]
    pub fn all() -> Self {
        Self {
            inner: AccessCapability::ALL.iter().copied().collect(),
        }
    }

    /// Inserts `cap` into the set, returning `true` if it was newly inserted.
    pub fn insert(&mut self, cap: AccessCapability) -> bool {
        self.inner.insert(cap)
    }

    /// Builder-style helper returning `self` with `cap` added.
    #[must_use]
    pub fn with(mut self, cap: AccessCapability) -> Self {
        self.inner.insert(cap);
        self
    }

    /// Removes `cap` from the set, returning `true` if it was present.
    pub fn remove(&mut self, cap: AccessCapability) -> bool {
        self.inner.remove(&cap)
    }

    /// Returns `true` if `cap` is granted in this set.
    #[must_use]
    pub fn contains(&self, cap: AccessCapability) -> bool {
        self.inner.contains(&cap)
    }

    /// Returns `true` if no capabilities are granted.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// Returns the number of granted capabilities.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// Returns `true` if every capability in `self` is also present in `other`.
    #[must_use]
    pub fn is_subset_of(&self, other: &Self) -> bool {
        self.inner.is_subset(&other.inner)
    }

    /// Returns the union of `self` and `other`.
    #[must_use]
    pub fn union(&self, other: &Self) -> Self {
        Self {
            inner: self.inner.union(&other.inner).copied().collect(),
        }
    }

    /// Returns the intersection of `self` and `other`.
    #[must_use]
    pub fn intersection(&self, other: &Self) -> Self {
        Self {
            inner: self.inner.intersection(&other.inner).copied().collect(),
        }
    }

    /// Returns `self` with all capabilities from `other` removed.
    #[must_use]
    pub fn without(&self, other: &Self) -> Self {
        Self {
            inner: self.inner.difference(&other.inner).copied().collect(),
        }
    }

    /// Iterates over all granted capabilities in deterministic order.
    pub fn iter(&self) -> impl Iterator<Item = AccessCapability> + '_ {
        self.inner.iter().copied()
    }

    /// Returns canonical snake_case names for every granted capability in deterministic order.
    #[must_use]
    pub fn names(&self) -> Vec<&'static str> {
        self.inner.iter().map(|cap| cap.as_str()).collect()
    }
}

impl FromIterator<AccessCapability> for AccessCapabilities {
    fn from_iter<T: IntoIterator<Item = AccessCapability>>(iter: T) -> Self {
        Self {
            inner: iter.into_iter().collect(),
        }
    }
}

/// High-level permission preset defining default v2 capabilities and rollback guardrails.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PermissionPreset {
    /// Full access for the host owner's own devices.
    MyDevices,
    /// Desktop-only access without seamless apps grants.
    DesktopOnly,
    /// Seamless applications access without full desktop exposure.
    AppsOnly,
    /// Access restricted strictly to an explicit `allowed_app_ids` allowlist.
    SelectedApps,
    /// Read-only remote desktop viewing without input, clipboard, or apps.
    ViewOnly,
    /// Custom explicitly curated capability set.
    Custom,
}

impl PermissionPreset {
    /// Returns the default [`AccessCapabilities`] for this preset.
    #[must_use]
    pub fn default_capabilities(self) -> AccessCapabilities {
        match self {
            Self::MyDevices => AccessCapabilities::all(),
            Self::DesktopOnly => [
                AccessCapability::DesktopView,
                AccessCapability::DesktopControl,
                AccessCapability::ClipboardText,
                AccessCapability::AudioHost,
            ]
            .into_iter()
            .collect(),
            Self::AppsOnly => [
                AccessCapability::AppsCatalog,
                AccessCapability::AppsLaunch,
                AccessCapability::AppsAttach,
                AccessCapability::AppsMirror,
                AccessCapability::AppsInput,
                AccessCapability::ClipboardText,
                AccessCapability::AudioApp,
            ]
            .into_iter()
            .collect(),
            Self::SelectedApps => [
                AccessCapability::AppsLaunch,
                AccessCapability::AppsAttach,
                AccessCapability::AppsMirror,
                AccessCapability::AppsInput,
                AccessCapability::ClipboardText,
                AccessCapability::AudioApp,
            ]
            .into_iter()
            .collect(),
            Self::ViewOnly => [AccessCapability::DesktopView].into_iter().collect(),
            Self::Custom => AccessCapabilities::empty(),
        }
    }

    /// Returns the canonical snake_case string name for this preset.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MyDevices => "my_devices",
            Self::DesktopOnly => "desktop_only",
            Self::AppsOnly => "apps_only",
            Self::SelectedApps => "selected_apps",
            Self::ViewOnly => "view_only",
            Self::Custom => "custom",
        }
    }

    /// Parses a [`PermissionPreset`] from its string name.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::InvalidInput`] if `raw` is not a recognized preset.
    pub fn parse(raw: &str) -> Result<Self, MvpError> {
        let normalized = raw.trim().to_ascii_lowercase().replace('-', "_");
        match normalized.as_str() {
            "my_devices" => Ok(Self::MyDevices),
            "desktop_only" => Ok(Self::DesktopOnly),
            "apps_only" => Ok(Self::AppsOnly),
            "selected_apps" => Ok(Self::SelectedApps),
            "view_only" => Ok(Self::ViewOnly),
            "custom" => Ok(Self::Custom),
            other => Err(MvpError::InvalidInput(format!(
                "unknown permission preset `{other}`"
            ))),
        }
    }
}

impl fmt::Display for PermissionPreset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Access role establishing the upper capability ceiling for a person or peer device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    /// Host owner with full authority including remote authentication and session administration.
    Owner,
    /// Host administrator with session administration, wake, and USB capabilities, but not owner-only remote auth.
    Administrator,
    /// Standard user with desktop, apps, file transfer, and standard peripheral capabilities.
    User,
    /// Restricted guest limited to apps-scoped access, clipboard text, app audio, and read-only shared folders.
    Guest,
}

impl Role {
    /// Returns the maximum [`AccessCapabilities`] allowed for this role.
    #[must_use]
    pub fn capability_ceiling(self) -> AccessCapabilities {
        match self {
            Self::Owner => AccessCapabilities::all(),
            Self::Administrator => {
                let mut caps = AccessCapabilities::all();
                caps.remove(AccessCapability::RemoteAuth);
                caps
            }
            Self::User => {
                let mut caps = Self::Administrator.capability_ceiling();
                caps.remove(AccessCapability::AdminSessions);
                caps.remove(AccessCapability::Usb);
                caps.remove(AccessCapability::Wake);
                caps
            }
            Self::Guest => [
                AccessCapability::AppsCatalog,
                AccessCapability::AppsLaunch,
                AccessCapability::AppsAttach,
                AccessCapability::AppsMirror,
                AccessCapability::AppsInput,
                AccessCapability::ClipboardText,
                AccessCapability::AudioApp,
                AccessCapability::SharedFoldersRo,
            ]
            .into_iter()
            .collect(),
        }
    }

    /// Returns the canonical lowercase string name for this role.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Administrator => "administrator",
            Self::User => "user",
            Self::Guest => "guest",
        }
    }

    /// Parses a [`Role`] from its string representation.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::InvalidInput`] if `raw` is not a recognized role.
    pub fn parse(raw: &str) -> Result<Self, MvpError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "owner" => Ok(Self::Owner),
            "administrator" | "admin" => Ok(Self::Administrator),
            "user" => Ok(Self::User),
            "guest" => Ok(Self::Guest),
            other => Err(MvpError::InvalidInput(format!("unknown role `{other}`"))),
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Duration policy governing when a peer access grant expires.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GrantDuration {
    /// Valid for a single connection and revoked upon disconnect.
    SingleConnection,
    /// Valid until a relative/timed Unix timestamp (`now_secs >= expires_at_secs` is expired).
    Timed {
        /// Expiration timestamp in Unix seconds.
        expires_at_secs: u64,
    },
    /// Valid until a scheduled calendar date/time (`now_secs >= expires_at_secs` is expired).
    Dated {
        /// Expiration timestamp in Unix seconds.
        expires_at_secs: u64,
    },
    /// Valid until explicitly blocked, revoked, or unpaired.
    Permanent,
}

impl GrantDuration {
    /// Returns `true` when this grant has expired at `now_secs`.
    #[must_use]
    pub const fn is_expired(self, now_secs: u64) -> bool {
        match self {
            Self::Timed { expires_at_secs } | Self::Dated { expires_at_secs } => {
                now_secs >= expires_at_secs
            }
            Self::SingleConnection | Self::Permanent => false,
        }
    }
}

/// Explicitly shared host folder grant attached to a peer policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedFolderGrant {
    /// Stable identifier for this shared folder grant.
    pub id: String,
    /// Host filesystem path shared with the peer.
    pub host_path: String,
    /// Whether write access is granted (`false` means read-only).
    pub read_write: bool,
    /// Optional expiration timestamp in Unix seconds (`now_secs >= expires_at_secs` is expired).
    pub expires_at_secs: Option<u64>,
}

impl SharedFolderGrant {
    /// Returns `true` when this shared folder grant has not expired at `now_secs`.
    #[must_use]
    pub const fn is_active(&self, now_secs: u64) -> bool {
        match self.expires_at_secs {
            Some(expires_at) => now_secs < expires_at,
            None => true,
        }
    }
}

/// Identity record for a human person whose explicitly approved devices are bounded by a [`Role`].
///
/// People are keyed strictly by `person_id`: identical `display_name` values never merge records
/// or authorize unapproved devices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonRecord {
    /// Stable canonical identifier for this person.
    pub person_id: String,
    /// Human-readable display name (not unique; never used for authorization).
    pub display_name: String,
    /// Maximum role ceiling enforced on every device enrolled under this person.
    pub role: Role,
    /// Explicitly approved device identifiers belonging to this person.
    pub approved_device_ids: Vec<String>,
}

/// Organizational collection classification for a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeviceCollectionKind {
    /// Devices owned by the local user.
    MyDevices,
    /// Devices shared with the local user by another person.
    SharedWithMe,
}

impl DeviceCollectionKind {
    /// Returns the canonical snake_case string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MyDevices => "my_devices",
            Self::SharedWithMe => "shared_with_me",
        }
    }

    /// Parses a [`DeviceCollectionKind`] from its string representation.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::InvalidInput`] if `raw` is not recognized.
    pub fn parse(raw: &str) -> Result<Self, MvpError> {
        let normalized = raw.trim().to_ascii_lowercase().replace('-', "_");
        match normalized.as_str() {
            "my_devices" => Ok(Self::MyDevices),
            "shared_with_me" => Ok(Self::SharedWithMe),
            other => Err(MvpError::InvalidInput(format!(
                "unknown device collection kind `{other}`"
            ))),
        }
    }
}

impl fmt::Display for DeviceCollectionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Purely organizational grouping of devices for UI sorting/filtering.
///
/// Groups NEVER confer, elevate, or inherit any access permissions or capabilities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceGroup {
    /// Stable group identifier.
    pub group_id: String,
    /// Human-readable group name.
    pub name: String,
    /// Optional UI icon name or symbol.
    pub icon: Option<String>,
    /// Device identifiers visually organized under this group.
    pub member_device_ids: Vec<String>,
}

/// Per-device v2 access policy persisted in the rollback-safe `access-policy.json` sidecar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerAccessPolicy {
    /// Stable device identifier matching [`PairedDevice::device_id`].
    pub device_id: String,
    /// Optional associated [`PersonRecord::person_id`].
    pub person_id: Option<String>,
    /// Assigned [`Role`] bounding effective capabilities.
    pub role: Role,
    /// Selected [`PermissionPreset`].
    pub preset: PermissionPreset,
    /// Organizational collection classification.
    pub collection: DeviceCollectionKind,
    /// Granted v2 capabilities.
    pub capabilities: AccessCapabilities,
    /// Explicit application allowlist enforced when `preset == PermissionPreset::SelectedApps`.
    pub allowed_app_ids: Vec<String>,
    /// Shared host folder grants.
    pub shared_folders: Vec<SharedFolderGrant>,
    /// Grant lifetime and expiration policy.
    pub duration: GrantDuration,
    /// Temporarily blocks access without deleting pairing or policy metadata.
    pub blocked: bool,
    /// Permanently revokes access until explicitly re-paired.
    pub revoked: bool,
}

impl PeerAccessPolicy {
    /// Computes the rollback-safe legacy v0.1.5 [`DevicePermissions`] bitmask to store in
    /// `trust-store.json`.
    ///
    /// - Returns [`DevicePermissions::VIEW`] (plus `CONTROL`, `CLIPBOARD`, `FILE_TRANSFER`,
    ///   `AUDIO`, `WAKE` if granted) ONLY when `capabilities` contains
    ///   [`AccessCapability::DesktopView`], the policy is neither blocked nor revoked, `preset` is
    ///   not [`PermissionPreset::AppsOnly`] or [`PermissionPreset::SelectedApps`], and `role` is
    ///   not [`Role::Guest`].
    /// - For [`PermissionPreset::AppsOnly`], [`PermissionPreset::SelectedApps`], or
    ///   [`Role::Guest`], ALWAYS returns [`DevicePermissions::empty`] so a rolled-back v0.1.5 host
    ///   binary reading `trust-store.json` never exposes Desktop.
    #[must_use]
    pub fn legacy_trust_permissions(&self) -> DevicePermissions {
        if self.blocked
            || self.revoked
            || matches!(
                self.preset,
                PermissionPreset::AppsOnly | PermissionPreset::SelectedApps
            )
            || self.role == Role::Guest
            || !self.capabilities.contains(AccessCapability::DesktopView)
        {
            return DevicePermissions::empty();
        }

        let mut perms = DevicePermissions::VIEW;
        if self.capabilities.contains(AccessCapability::DesktopControl) {
            perms = perms.union(DevicePermissions::CONTROL);
        }
        if self.capabilities.contains(AccessCapability::ClipboardText) {
            perms = perms.union(DevicePermissions::CLIPBOARD);
        }
        if self.capabilities.contains(AccessCapability::FileTransfer) {
            perms = perms.union(DevicePermissions::FILE_TRANSFER);
        }
        if self.capabilities.contains(AccessCapability::AudioHost) {
            perms = perms.union(DevicePermissions::AUDIO);
        }
        if self.capabilities.contains(AccessCapability::Wake) {
            perms = perms.union(DevicePermissions::WAKE);
        }
        perms
    }
}

/// Type of remote session requested by an authenticated peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RequestedSessionKind {
    /// Full remote desktop session.
    Desktop,
    /// Application catalog listing session.
    AppsCatalog,
    /// Seamless application window session.
    AppWindow,
    /// Session targeting a specifically allowlisted application.
    SelectedApp,
}

/// Result of a successful v2 session authorization check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedSessionV2 {
    /// Matching paired device record from the trust store.
    pub device: PairedDevice,
    /// Effective [`PeerAccessPolicy`] applied for this session.
    pub policy: PeerAccessPolicy,
    /// Session kind that was authorized.
    pub session_kind: RequestedSessionKind,
    /// Authorized application identifier, when applicable.
    pub authorized_app_id: Option<String>,
    /// Effective capabilities after role and person ceiling enforcement.
    pub effective_capabilities: AccessCapabilities,
    /// Active (non-expired) shared folder grants permitted by effective capabilities.
    pub active_shared_folders: Vec<SharedFolderGrant>,
    /// `true` when authorization fell back to a legacy v0.1.5 trust record with no sidecar policy.
    pub legacy_fallback: bool,
}

/// Outcome of disconnecting a single paired device via the policy store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisconnectOutcome {
    /// Device identifier that was disconnected.
    pub device_id: String,
    /// `true` when the device's [`GrantDuration::SingleConnection`] grant was revoked on disconnect.
    pub single_connection_revoked: bool,
}

/// In-memory v2 access policy store managing peer policies, people, and organizational groups.
#[derive(Debug, Clone, Default)]
pub struct InMemoryAccessPolicyStore {
    policies: BTreeMap<String, PeerAccessPolicy>,
    people: BTreeMap<String, PersonRecord>,
    groups: BTreeMap<String, DeviceGroup>,
}

impl InMemoryAccessPolicyStore {
    /// Creates an empty [`InMemoryAccessPolicyStore`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or updates a [`PeerAccessPolicy`].
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::InvalidInput`] if `device_id` or any `shared_folders` entry is blank.
    pub fn upsert_policy(&mut self, mut policy: PeerAccessPolicy) -> Result<(), MvpError> {
        if policy.device_id.trim().is_empty() {
            return Err(MvpError::InvalidInput(
                "policy device_id must not be empty".to_string(),
            ));
        }
        if let Some(pid) = &policy.person_id {
            if pid.trim().is_empty() {
                return Err(MvpError::InvalidInput(
                    "policy person_id must not be blank".to_string(),
                ));
            }
        }
        for folder in &policy.shared_folders {
            if folder.id.trim().is_empty() || folder.host_path.trim().is_empty() {
                return Err(MvpError::InvalidInput(
                    "shared folder grant id and host_path must not be empty".to_string(),
                ));
            }
        }
        policy.allowed_app_ids = dedup_non_empty(policy.allowed_app_ids);
        self.policies.insert(policy.device_id.clone(), policy);
        Ok(())
    }

    /// Looks up a [`PeerAccessPolicy`] by `device_id`.
    #[must_use]
    pub fn get_policy(&self, device_id: &str) -> Option<&PeerAccessPolicy> {
        self.policies.get(device_id)
    }

    /// Returns all persisted peer access policies in deterministic `device_id` order.
    #[must_use]
    pub fn list_policies(&self) -> Vec<&PeerAccessPolicy> {
        self.policies.values().collect()
    }

    /// Blocks or unblocks a single device without deleting its pairing record.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Unauthorized`] if `device_id` has no policy record.
    pub fn block_device(
        &mut self,
        device_id: &str,
        blocked: bool,
    ) -> Result<PeerAccessPolicy, MvpError> {
        let policy = self.policies.get_mut(device_id).ok_or_else(|| {
            MvpError::Unauthorized(format!("unknown device policy `{device_id}`"))
        })?;
        policy.blocked = blocked;
        Ok(policy.clone())
    }

    /// Revokes a single device's v2 access policy.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Unauthorized`] if `device_id` has no policy record.
    pub fn revoke_device(&mut self, device_id: &str) -> Result<PeerAccessPolicy, MvpError> {
        let policy = self.policies.get_mut(device_id).ok_or_else(|| {
            MvpError::Unauthorized(format!("unknown device policy `{device_id}`"))
        })?;
        policy.revoked = true;
        Ok(policy.clone())
    }

    /// Disconnects a single device, automatically revoking [`GrantDuration::SingleConnection`]
    /// grants so they cannot reconnect.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Unauthorized`] if `device_id` has no policy record.
    pub fn disconnect_device(&mut self, device_id: &str) -> Result<DisconnectOutcome, MvpError> {
        let policy = self.policies.get_mut(device_id).ok_or_else(|| {
            MvpError::Unauthorized(format!("unknown device policy `{device_id}`"))
        })?;
        let single_connection_revoked =
            if matches!(policy.duration, GrantDuration::SingleConnection) {
                policy.revoked = true;
                true
            } else {
                false
            };
        Ok(DisconnectOutcome {
            device_id: device_id.to_string(),
            single_connection_revoked,
        })
    }

    /// Unpairs a single device by removing its policy, scrubbing it from people and groups, and
    /// revoking its trust store entry.
    ///
    /// # Errors
    ///
    /// Propagates any error from [`TrustStore::revoke`] when the device exists in `trust`.
    pub fn unpair_device(
        &mut self,
        device_id: &str,
        trust: &mut dyn TrustStore,
    ) -> Result<(), MvpError> {
        if device_id.trim().is_empty() {
            return Err(MvpError::InvalidInput(
                "device_id must not be empty".to_string(),
            ));
        }
        self.policies.remove(device_id);
        for person in self.people.values_mut() {
            person.approved_device_ids.retain(|id| id != device_id);
        }
        for group in self.groups.values_mut() {
            group.member_device_ids.retain(|id| id != device_id);
        }
        if trust.get_by_id(device_id).is_some() {
            trust.revoke(device_id)?;
        }
        Ok(())
    }

    /// Inserts or updates a [`PersonRecord`] strictly keyed by `person_id`.
    ///
    /// Identical `display_name` values never merge distinct people.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::InvalidInput`] if `person_id` or `display_name` is blank.
    pub fn upsert_person(&mut self, mut person: PersonRecord) -> Result<(), MvpError> {
        if person.person_id.trim().is_empty() {
            return Err(MvpError::InvalidInput(
                "person_id must not be empty".to_string(),
            ));
        }
        if person.display_name.trim().is_empty() {
            return Err(MvpError::InvalidInput(
                "person display_name must not be empty".to_string(),
            ));
        }
        person.approved_device_ids = dedup_non_empty(person.approved_device_ids);
        self.people.insert(person.person_id.clone(), person);
        Ok(())
    }

    /// Looks up a [`PersonRecord`] by its canonical `person_id`.
    #[must_use]
    pub fn get_person(&self, person_id: &str) -> Option<&PersonRecord> {
        self.people.get(person_id)
    }

    /// Returns all person records in deterministic `person_id` order.
    #[must_use]
    pub fn list_people(&self) -> Vec<&PersonRecord> {
        self.people.values().collect()
    }

    /// Enrolls a device under `person_id`, strictly enforcing that requested capabilities and role
    /// do not exceed the person's role capability ceiling (`requested <= person_role_ceiling`).
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Unauthorized`] if `person_id` is unknown, if `policy.person_id` points
    /// to a different person, or if requested capabilities/role exceed the person's role ceiling.
    /// Returns [`MvpError::InvalidInput`] if `policy` has blank identifiers.
    pub fn enroll_person_device(
        &mut self,
        person_id: &str,
        mut policy: PeerAccessPolicy,
    ) -> Result<PeerAccessPolicy, MvpError> {
        let person_ceiling = {
            let person = self
                .people
                .get(person_id)
                .ok_or_else(|| MvpError::Unauthorized(format!("unknown person `{person_id}`")))?;
            person.role.capability_ceiling()
        };

        if let Some(existing_pid) = &policy.person_id {
            if existing_pid != person_id {
                return Err(MvpError::Unauthorized(format!(
                    "policy person_id `{existing_pid}` does not match enrollment target `{person_id}`"
                )));
            }
        }
        if !policy.capabilities.is_subset_of(&person_ceiling) {
            return Err(MvpError::Unauthorized(format!(
                "requested capabilities exceed role ceiling for person `{person_id}`"
            )));
        }
        if !policy
            .role
            .capability_ceiling()
            .is_subset_of(&person_ceiling)
        {
            return Err(MvpError::Unauthorized(format!(
                "requested role `{}` exceeds role ceiling for person `{person_id}`",
                policy.role
            )));
        }

        policy.person_id = Some(person_id.to_string());
        let device_id = policy.device_id.clone();
        self.upsert_policy(policy.clone())?;

        if let Some(person) = self.people.get_mut(person_id) {
            if !person.approved_device_ids.iter().any(|id| id == &device_id) {
                person.approved_device_ids.push(device_id);
            }
        }
        Ok(policy)
    }

    /// Performs an immediate person-wide access cutoff, revoking every device enrolled under or
    /// referencing `person_id` and clearing `approved_device_ids`.
    ///
    /// Returns the deterministic list of revoked device identifiers.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Unauthorized`] if `person_id` is unknown.
    pub fn revoke_person(&mut self, person_id: &str) -> Result<Vec<String>, MvpError> {
        let approved_ids = {
            let person = self
                .people
                .get_mut(person_id)
                .ok_or_else(|| MvpError::Unauthorized(format!("unknown person `{person_id}`")))?;
            std::mem::take(&mut person.approved_device_ids)
        };

        let mut revoked_set: BTreeSet<String> = approved_ids.into_iter().collect();
        for (dev_id, policy) in &mut self.policies {
            if policy.person_id.as_deref() == Some(person_id) || revoked_set.contains(dev_id) {
                policy.revoked = true;
                revoked_set.insert(dev_id.clone());
            }
        }

        Ok(revoked_set.into_iter().collect())
    }

    /// Inserts or updates a purely organizational [`DeviceGroup`].
    ///
    /// Groups never confer or inherit permissions.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::InvalidInput`] if `group_id` or `name` is blank.
    pub fn upsert_group(&mut self, mut group: DeviceGroup) -> Result<(), MvpError> {
        if group.group_id.trim().is_empty() {
            return Err(MvpError::InvalidInput(
                "group_id must not be empty".to_string(),
            ));
        }
        if group.name.trim().is_empty() {
            return Err(MvpError::InvalidInput(
                "group name must not be empty".to_string(),
            ));
        }
        group.member_device_ids = dedup_non_empty(group.member_device_ids);
        self.groups.insert(group.group_id.clone(), group);
        Ok(())
    }

    /// Looks up a [`DeviceGroup`] by `group_id`.
    #[must_use]
    pub fn get_group(&self, group_id: &str) -> Option<&DeviceGroup> {
        self.groups.get(group_id)
    }

    /// Returns all organizational device groups in deterministic `group_id` order.
    #[must_use]
    pub fn list_groups(&self) -> Vec<&DeviceGroup> {
        self.groups.values().collect()
    }

    /// Removes a [`DeviceGroup`] by `group_id`, returning `true` if it existed.
    pub fn remove_group(&mut self, group_id: &str) -> bool {
        self.groups.remove(group_id).is_some()
    }

    /// Adds a device identifier to an existing organizational group (confers zero permissions).
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::InvalidInput`] if `device_id` is blank or `group_id` does not exist.
    pub fn add_device_to_group(
        &mut self,
        group_id: &str,
        device_id: &str,
    ) -> Result<DeviceGroup, MvpError> {
        if device_id.trim().is_empty() {
            return Err(MvpError::InvalidInput(
                "device_id must not be empty".to_string(),
            ));
        }
        let group = self
            .groups
            .get_mut(group_id)
            .ok_or_else(|| MvpError::InvalidInput(format!("unknown device group `{group_id}`")))?;
        if !group.member_device_ids.iter().any(|id| id == device_id) {
            group.member_device_ids.push(device_id.to_string());
        }
        Ok(group.clone())
    }

    /// Removes a device identifier from an existing organizational group.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::InvalidInput`] if `group_id` does not exist.
    pub fn remove_device_from_group(
        &mut self,
        group_id: &str,
        device_id: &str,
    ) -> Result<DeviceGroup, MvpError> {
        let group = self
            .groups
            .get_mut(group_id)
            .ok_or_else(|| MvpError::InvalidInput(format!("unknown device group `{group_id}`")))?;
        group.member_device_ids.retain(|id| id != device_id);
        Ok(group.clone())
    }

    /// Authorizes an incoming peer certificate fingerprint for a v2 remote session.
    ///
    /// - Rejects unknown or revoked peers in `trust` immediately.
    /// - For legacy peers with no sidecar [`PeerAccessPolicy`], preserves existing Desktop rights
    ///   derived from `trust` WITHOUT silently granting any Apps capabilities.
    /// - For peers with a sidecar policy, enforces `revoked`, `blocked`, `duration` expiration,
    ///   person-approval binding and role ceilings, scoped Desktop denial for `AppsOnly` /
    ///   `SelectedApps`, and `allowed_app_ids` for `SelectedApps` without requiring legacy
    ///   [`DevicePermissions::VIEW`].
    /// - Organizational [`DeviceGroup`] membership is never consulted and confers zero grants.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Unauthorized`] on any authentication, revocation, expiration, role,
    /// scope, or allowlist denial.
    pub fn authorize_session_v2(
        &self,
        trust: &dyn TrustStore,
        fp: &DeviceFingerprint,
        kind: RequestedSessionKind,
        requested_app_id: Option<&str>,
        now_secs: u64,
    ) -> Result<AuthorizedSessionV2, MvpError> {
        let Some(device) = trust.get_by_fingerprint(fp) else {
            return Err(MvpError::Unauthorized(
                "unpaired device fingerprint: Tailscale membership alone does not grant host access"
                    .to_string(),
            ));
        };
        if device.revoked {
            return Err(MvpError::Unauthorized(format!(
                "device `{}` trust has been revoked",
                device.device_id
            )));
        }

        let Some(policy) = self.policies.get(&device.device_id) else {
            return authorize_legacy_fallback(device, kind);
        };

        if policy.revoked {
            return Err(MvpError::Unauthorized(format!(
                "device `{}` access policy has been revoked",
                device.device_id
            )));
        }
        if policy.blocked {
            return Err(MvpError::Unauthorized(format!(
                "device `{}` is currently blocked",
                device.device_id
            )));
        }
        if policy.duration.is_expired(now_secs) {
            return Err(MvpError::Unauthorized(format!(
                "device `{}` access grant has expired",
                device.device_id
            )));
        }

        let role_ceiling = policy.role.capability_ceiling();
        let ceiling = if let Some(person_id) = &policy.person_id {
            let Some(person) = self.people.get(person_id) else {
                return Err(MvpError::Unauthorized(format!(
                    "device `{}` references unknown person `{person_id}`",
                    device.device_id
                )));
            };
            if !person
                .approved_device_ids
                .iter()
                .any(|id| id == &device.device_id)
            {
                return Err(MvpError::Unauthorized(format!(
                    "device `{}` is not an approved device for person `{person_id}`",
                    device.device_id
                )));
            }
            role_ceiling.intersection(&person.role.capability_ceiling())
        } else {
            role_ceiling
        };

        let effective_capabilities = policy.capabilities.intersection(&ceiling);
        let authorized_app_id =
            authorize_requested_kind(policy, &effective_capabilities, kind, requested_app_id)?;

        let active_shared_folders = policy
            .shared_folders
            .iter()
            .filter(|folder| {
                folder.is_active(now_secs)
                    && if folder.read_write {
                        effective_capabilities.contains(AccessCapability::SharedFoldersRw)
                    } else {
                        effective_capabilities.contains(AccessCapability::SharedFoldersRo)
                            || effective_capabilities.contains(AccessCapability::SharedFoldersRw)
                    }
            })
            .cloned()
            .collect();

        Ok(AuthorizedSessionV2 {
            device: device.clone(),
            policy: policy.clone(),
            session_kind: kind,
            authorized_app_id,
            effective_capabilities,
            active_shared_folders,
            legacy_fallback: false,
        })
    }
}

/// File-backed v2 access policy store persisting `access-policy.json` atomically (`0600`) with
/// cross-process advisory file locking and reload-before-write concurrency protection.
#[derive(Debug, Clone)]
pub struct FileAccessPolicyStore {
    path: PathBuf,
    inner: InMemoryAccessPolicyStore,
}

impl FileAccessPolicyStore {
    /// Opens an existing `access-policy.json` file at `path` or initializes an empty store if absent.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Storage`] when an existing file cannot be read, fails strict
    /// `schema_version == 1` validation, or contains malformed JSON.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, MvpError> {
        let path = path.into();
        let inner = if path.exists() {
            let _lock = FileLockGuard::acquire_shared(&path)?;
            Self::load_from_disk(&path)?
        } else {
            InMemoryAccessPolicyStore::new()
        };
        Ok(Self { path, inner })
    }

    /// Reloads the in-memory view of `access-policy.json` from disk under a shared advisory lock.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Storage`] if reading or parsing fails.
    pub fn reload(&mut self) -> Result<(), MvpError> {
        if self.path.exists() {
            let _lock = FileLockGuard::acquire_shared(&self.path)?;
            self.inner = Self::load_from_disk(&self.path)?;
        } else {
            self.inner = InMemoryAccessPolicyStore::new();
        }
        Ok(())
    }

    /// Returns the filesystem path where this access policy store is persisted.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Inserts or updates a [`PeerAccessPolicy`] atomically under an exclusive advisory lock.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::InvalidInput`] for invalid policy fields or [`MvpError::Storage`] on I/O failure.
    pub fn upsert_policy(&mut self, policy: PeerAccessPolicy) -> Result<(), MvpError> {
        self.mutate_locked(|store| store.upsert_policy(policy))
    }

    /// Looks up a [`PeerAccessPolicy`] by `device_id`.
    #[must_use]
    pub fn get_policy(&self, device_id: &str) -> Option<&PeerAccessPolicy> {
        self.inner.get_policy(device_id)
    }

    /// Returns all persisted peer access policies in deterministic `device_id` order.
    #[must_use]
    pub fn list_policies(&self) -> Vec<&PeerAccessPolicy> {
        self.inner.list_policies()
    }

    /// Blocks or unblocks a single device atomically on disk.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Unauthorized`] if `device_id` is unknown or [`MvpError::Storage`] on I/O failure.
    pub fn block_device(
        &mut self,
        device_id: &str,
        blocked: bool,
    ) -> Result<PeerAccessPolicy, MvpError> {
        self.mutate_locked(|store| store.block_device(device_id, blocked))
    }

    /// Revokes a single device's v2 access policy atomically on disk.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Unauthorized`] if `device_id` is unknown or [`MvpError::Storage`] on I/O failure.
    pub fn revoke_device(&mut self, device_id: &str) -> Result<PeerAccessPolicy, MvpError> {
        self.mutate_locked(|store| store.revoke_device(device_id))
    }

    /// Disconnects a single device atomically on disk, revoking [`GrantDuration::SingleConnection`]
    /// grants automatically.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Unauthorized`] if `device_id` is unknown or [`MvpError::Storage`] on I/O failure.
    pub fn disconnect_device(&mut self, device_id: &str) -> Result<DisconnectOutcome, MvpError> {
        self.mutate_locked(|store| store.disconnect_device(device_id))
    }

    /// Unpairs a single device across both the policy store and the provided `trust` store.
    ///
    /// Revokes `trust` before acquiring the policy file lock so trust-store reload/locking is
    /// never nested inside the policy lock and stale in-memory caches cannot leave a paired peer
    /// active on disk.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::InvalidInput`] if `device_id` is blank, or propagates storage/trust errors.
    pub fn unpair_device(
        &mut self,
        device_id: &str,
        trust: &mut dyn TrustStore,
    ) -> Result<(), MvpError> {
        if device_id.trim().is_empty() {
            return Err(MvpError::InvalidInput(
                "device_id must not be empty".to_string(),
            ));
        }
        match trust.revoke(device_id) {
            Ok(_) => {}
            Err(MvpError::Unauthorized(_)) => {}
            Err(err) => return Err(err),
        }
        self.mutate_locked(|store| {
            store.policies.remove(device_id);
            for person in store.people.values_mut() {
                person.approved_device_ids.retain(|id| id != device_id);
            }
            for group in store.groups.values_mut() {
                group.member_device_ids.retain(|id| id != device_id);
            }
            Ok(())
        })
    }

    /// Inserts or updates a [`PersonRecord`] atomically on disk.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::InvalidInput`] if identifiers are blank or [`MvpError::Storage`] on I/O failure.
    pub fn upsert_person(&mut self, person: PersonRecord) -> Result<(), MvpError> {
        self.mutate_locked(|store| store.upsert_person(person))
    }

    /// Looks up a [`PersonRecord`] by its canonical `person_id`.
    #[must_use]
    pub fn get_person(&self, person_id: &str) -> Option<&PersonRecord> {
        self.inner.get_person(person_id)
    }

    /// Returns all person records in deterministic `person_id` order.
    #[must_use]
    pub fn list_people(&self) -> Vec<&PersonRecord> {
        self.inner.list_people()
    }

    /// Enrolls a device under `person_id` atomically on disk, enforcing `requested <= person_role_ceiling`.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Unauthorized`] on unknown person or capability/role escalation, or
    /// [`MvpError::InvalidInput`] / [`MvpError::Storage`] on validation/persistence errors.
    pub fn enroll_person_device(
        &mut self,
        person_id: &str,
        policy: PeerAccessPolicy,
    ) -> Result<PeerAccessPolicy, MvpError> {
        self.mutate_locked(|store| store.enroll_person_device(person_id, policy))
    }

    /// Immediately revokes all devices associated with `person_id` atomically on disk.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Unauthorized`] if `person_id` is unknown or [`MvpError::Storage`] on I/O failure.
    pub fn revoke_person(&mut self, person_id: &str) -> Result<Vec<String>, MvpError> {
        self.mutate_locked(|store| store.revoke_person(person_id))
    }

    /// Inserts or updates an organizational [`DeviceGroup`] atomically on disk.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::InvalidInput`] if fields are blank or [`MvpError::Storage`] on I/O failure.
    pub fn upsert_group(&mut self, group: DeviceGroup) -> Result<(), MvpError> {
        self.mutate_locked(|store| store.upsert_group(group))
    }

    /// Looks up a [`DeviceGroup`] by `group_id`.
    #[must_use]
    pub fn get_group(&self, group_id: &str) -> Option<&DeviceGroup> {
        self.inner.get_group(group_id)
    }

    /// Returns all organizational device groups in deterministic `group_id` order.
    #[must_use]
    pub fn list_groups(&self) -> Vec<&DeviceGroup> {
        self.inner.list_groups()
    }

    /// Removes an organizational [`DeviceGroup`] by `group_id` atomically on disk.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Storage`] on persistence failure.
    pub fn remove_group(&mut self, group_id: &str) -> Result<bool, MvpError> {
        self.mutate_locked(|store| Ok(store.remove_group(group_id)))
    }

    /// Adds a device identifier to an organizational group atomically on disk (confers zero grants).
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::InvalidInput`] if `device_id` is blank or `group_id` is unknown, or
    /// [`MvpError::Storage`] on persistence failure.
    pub fn add_device_to_group(
        &mut self,
        group_id: &str,
        device_id: &str,
    ) -> Result<DeviceGroup, MvpError> {
        self.mutate_locked(|store| store.add_device_to_group(group_id, device_id))
    }

    /// Removes a device identifier from an organizational group atomically on disk.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::InvalidInput`] if `group_id` is unknown or [`MvpError::Storage`] on I/O failure.
    pub fn remove_device_from_group(
        &mut self,
        group_id: &str,
        device_id: &str,
    ) -> Result<DeviceGroup, MvpError> {
        self.mutate_locked(|store| store.remove_device_from_group(group_id, device_id))
    }

    /// Authorizes an incoming peer connection against `trust` and this v2 access policy store.
    ///
    /// See [`InMemoryAccessPolicyStore::authorize_session_v2`] for full authorization semantics.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Unauthorized`] when the peer is untrusted, revoked, blocked, expired,
    /// unapproved for its person, or lacks scope/allowlist permission for `kind`.
    pub fn authorize_session_v2(
        &self,
        trust: &dyn TrustStore,
        fp: &DeviceFingerprint,
        kind: RequestedSessionKind,
        requested_app_id: Option<&str>,
        now_secs: u64,
    ) -> Result<AuthorizedSessionV2, MvpError> {
        self.inner
            .authorize_session_v2(trust, fp, kind, requested_app_id, now_secs)
    }

    fn load_from_disk(path: &Path) -> Result<InMemoryAccessPolicyStore, MvpError> {
        if !path.exists() {
            return Ok(InMemoryAccessPolicyStore::new());
        }
        let raw = fs::read_to_string(path).map_err(|err| {
            MvpError::Storage(format!("failed to read access policy store file: {err}"))
        })?;
        parse_access_policy_json(&raw)
    }

    fn persist_store(path: &Path, store: &InMemoryAccessPolicyStore) -> Result<(), MvpError> {
        let json = serialize_access_policy_json(store);
        write_file_atomic_secure(path, json.as_bytes())
    }

    fn mutate_locked<T>(
        &mut self,
        f: impl FnOnce(&mut InMemoryAccessPolicyStore) -> Result<T, MvpError>,
    ) -> Result<T, MvpError> {
        let _lock = FileLockGuard::acquire_exclusive(&self.path)?;
        let mut working = Self::load_from_disk(&self.path)?;
        let result = f(&mut working)?;
        Self::persist_store(&self.path, &working)?;
        self.inner = working;
        Ok(result)
    }
}

fn authorize_legacy_fallback(
    device: &PairedDevice,
    kind: RequestedSessionKind,
) -> Result<AuthorizedSessionV2, MvpError> {
    if !matches!(kind, RequestedSessionKind::Desktop) {
        return Err(MvpError::Unauthorized(format!(
            "legacy device `{}` does not have apps permission; explicit v2 grant required",
            device.device_id
        )));
    }
    if !device.permissions.contains(DevicePermissions::VIEW) {
        return Err(MvpError::Unauthorized(format!(
            "legacy device `{}` does not have `view` permission",
            device.device_id
        )));
    }

    let mut caps = AccessCapabilities::empty();
    caps.insert(AccessCapability::DesktopView);
    if device.permissions.contains(DevicePermissions::CONTROL) {
        caps.insert(AccessCapability::DesktopControl);
    }
    if device.permissions.contains(DevicePermissions::CLIPBOARD) {
        caps.insert(AccessCapability::ClipboardText);
    }
    if device
        .permissions
        .contains(DevicePermissions::FILE_TRANSFER)
    {
        caps.insert(AccessCapability::FileTransfer);
    }
    if device.permissions.contains(DevicePermissions::AUDIO) {
        caps.insert(AccessCapability::AudioHost);
    }
    if device.permissions.contains(DevicePermissions::WAKE) {
        caps.insert(AccessCapability::Wake);
    }

    let preset = if device.permissions.contains(DevicePermissions::CONTROL) {
        PermissionPreset::DesktopOnly
    } else {
        PermissionPreset::ViewOnly
    };

    let policy = PeerAccessPolicy {
        device_id: device.device_id.clone(),
        person_id: None,
        role: Role::User,
        preset,
        collection: DeviceCollectionKind::MyDevices,
        capabilities: caps.clone(),
        allowed_app_ids: Vec::new(),
        shared_folders: Vec::new(),
        duration: GrantDuration::Permanent,
        blocked: false,
        revoked: false,
    };

    Ok(AuthorizedSessionV2 {
        device: device.clone(),
        policy,
        session_kind: RequestedSessionKind::Desktop,
        authorized_app_id: None,
        effective_capabilities: caps,
        active_shared_folders: Vec::new(),
        legacy_fallback: true,
    })
}

fn authorize_requested_kind(
    policy: &PeerAccessPolicy,
    effective: &AccessCapabilities,
    kind: RequestedSessionKind,
    requested_app_id: Option<&str>,
) -> Result<Option<String>, MvpError> {
    match kind {
        RequestedSessionKind::Desktop => {
            if matches!(
                policy.preset,
                PermissionPreset::AppsOnly | PermissionPreset::SelectedApps
            ) || !effective.contains(AccessCapability::DesktopView)
            {
                return Err(MvpError::Unauthorized(format!(
                    "device `{}` is not authorized for desktop access (scoped denial)",
                    policy.device_id
                )));
            }
            Ok(None)
        }
        RequestedSessionKind::AppsCatalog => {
            if !effective.contains(AccessCapability::AppsCatalog) {
                return Err(MvpError::Unauthorized(format!(
                    "device `{}` is not authorized for apps catalog access",
                    policy.device_id
                )));
            }
            Ok(None)
        }
        RequestedSessionKind::AppWindow => {
            if !has_app_window_capability(effective) {
                return Err(MvpError::Unauthorized(format!(
                    "device `{}` is not authorized for app window sessions",
                    policy.device_id
                )));
            }
            if policy.preset == PermissionPreset::SelectedApps {
                let app_id = require_allowlisted_app(policy, requested_app_id)?;
                return Ok(Some(app_id));
            }
            Ok(requested_app_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned))
        }
        RequestedSessionKind::SelectedApp => {
            if !has_app_window_capability(effective) {
                return Err(MvpError::Unauthorized(format!(
                    "device `{}` is not authorized for selected app sessions",
                    policy.device_id
                )));
            }
            if policy.preset == PermissionPreset::SelectedApps || !policy.allowed_app_ids.is_empty()
            {
                let app_id = require_allowlisted_app(policy, requested_app_id)?;
                return Ok(Some(app_id));
            }
            let app_id = requested_app_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    MvpError::Unauthorized(format!(
                        "device `{}` must specify a target app_id for selected app access",
                        policy.device_id
                    ))
                })?;
            Ok(Some(app_id.to_string()))
        }
    }
}

fn has_app_window_capability(caps: &AccessCapabilities) -> bool {
    caps.contains(AccessCapability::AppsLaunch)
        || caps.contains(AccessCapability::AppsAttach)
        || caps.contains(AccessCapability::AppsMirror)
}

fn require_allowlisted_app(
    policy: &PeerAccessPolicy,
    requested_app_id: Option<&str>,
) -> Result<String, MvpError> {
    let app_id = requested_app_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            MvpError::Unauthorized(format!(
                "device `{}` requires an explicit allowlisted app_id",
                policy.device_id
            ))
        })?;
    if !policy
        .allowed_app_ids
        .iter()
        .any(|allowed| allowed == app_id)
    {
        return Err(MvpError::Unauthorized(format!(
            "device `{}` is not authorized for app `{app_id}`",
            policy.device_id
        )));
    }
    Ok(app_id.to_string())
}

fn dedup_non_empty(items: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in items {
        let trimmed = item.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn serialize_access_policy_json(store: &InMemoryAccessPolicyStore) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    let _ = writeln!(out, "  \"schema_version\": {ACCESS_POLICY_SCHEMA_VERSION},");

    // Policies
    out.push_str("  \"policies\": [");
    if store.policies.is_empty() {
        out.push_str("],\n");
    } else {
        out.push('\n');
        let total = store.policies.len();
        for (idx, p) in store.policies.values().enumerate() {
            out.push_str("    {\n");
            let _ = writeln!(out, "      \"device_id\": {},", json_escape(&p.device_id));
            match &p.person_id {
                Some(pid) => {
                    let _ = writeln!(out, "      \"person_id\": {},", json_escape(pid));
                }
                None => out.push_str("      \"person_id\": null,\n"),
            }
            let _ = writeln!(out, "      \"role\": {},", json_escape(p.role.as_str()));
            let _ = writeln!(out, "      \"preset\": {},", json_escape(p.preset.as_str()));
            let _ = writeln!(
                out,
                "      \"collection\": {},",
                json_escape(p.collection.as_str())
            );
            let caps_json = format_string_array(&p.capabilities.names());
            let _ = writeln!(out, "      \"capabilities\": {caps_json},");
            let app_refs: Vec<&str> = p.allowed_app_ids.iter().map(String::as_str).collect();
            let _ = writeln!(
                out,
                "      \"allowed_app_ids\": {},",
                format_string_array(&app_refs)
            );
            write_shared_folders_json(&mut out, &p.shared_folders);
            write_duration_json(&mut out, p.duration);
            let _ = writeln!(out, "      \"blocked\": {},", p.blocked);
            let _ = writeln!(out, "      \"revoked\": {}", p.revoked);
            out.push_str("    }");
            if idx + 1 < total {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ],\n");
    }

    // People
    out.push_str("  \"people\": [");
    if store.people.is_empty() {
        out.push_str("],\n");
    } else {
        out.push('\n');
        let total = store.people.len();
        for (idx, person) in store.people.values().enumerate() {
            out.push_str("    {\n");
            let _ = writeln!(
                out,
                "      \"person_id\": {},",
                json_escape(&person.person_id)
            );
            let _ = writeln!(
                out,
                "      \"display_name\": {},",
                json_escape(&person.display_name)
            );
            let _ = writeln!(
                out,
                "      \"role\": {},",
                json_escape(person.role.as_str())
            );
            let dev_refs: Vec<&str> = person
                .approved_device_ids
                .iter()
                .map(String::as_str)
                .collect();
            let _ = writeln!(
                out,
                "      \"approved_device_ids\": {}",
                format_string_array(&dev_refs)
            );
            out.push_str("    }");
            if idx + 1 < total {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ],\n");
    }

    // Groups
    out.push_str("  \"groups\": [");
    if store.groups.is_empty() {
        out.push_str("]\n");
    } else {
        out.push('\n');
        let total = store.groups.len();
        for (idx, group) in store.groups.values().enumerate() {
            out.push_str("    {\n");
            let _ = writeln!(out, "      \"group_id\": {},", json_escape(&group.group_id));
            let _ = writeln!(out, "      \"name\": {},", json_escape(&group.name));
            match &group.icon {
                Some(icon) => {
                    let _ = writeln!(out, "      \"icon\": {},", json_escape(icon));
                }
                None => out.push_str("      \"icon\": null,\n"),
            }
            let dev_refs: Vec<&str> = group.member_device_ids.iter().map(String::as_str).collect();
            let _ = writeln!(
                out,
                "      \"member_device_ids\": {}",
                format_string_array(&dev_refs)
            );
            out.push_str("    }");
            if idx + 1 < total {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ]\n");
    }

    out.push_str("}\n");
    out
}

fn format_string_array(items: &[&str]) -> String {
    let mut out = String::from("[");
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        out.push_str(&json_escape(item));
    }
    out.push(']');
    out
}

fn write_shared_folders_json(out: &mut String, folders: &[SharedFolderGrant]) {
    if folders.is_empty() {
        out.push_str("      \"shared_folders\": [],\n");
        return;
    }
    out.push_str("      \"shared_folders\": [\n");
    let total = folders.len();
    for (idx, folder) in folders.iter().enumerate() {
        out.push_str("        {\n");
        let _ = writeln!(out, "          \"id\": {},", json_escape(&folder.id));
        let _ = writeln!(
            out,
            "          \"host_path\": {},",
            json_escape(&folder.host_path)
        );
        let _ = writeln!(out, "          \"read_write\": {},", folder.read_write);
        match folder.expires_at_secs {
            Some(ts) => {
                let _ = writeln!(out, "          \"expires_at_secs\": {ts}");
            }
            None => out.push_str("          \"expires_at_secs\": null\n"),
        }
        out.push_str("        }");
        if idx + 1 < total {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("      ],\n");
}

fn write_duration_json(out: &mut String, duration: GrantDuration) {
    match duration {
        GrantDuration::SingleConnection => {
            out.push_str("      \"duration\": { \"kind\": \"single_connection\" },\n");
        }
        GrantDuration::Timed { expires_at_secs } => {
            let _ = writeln!(
                out,
                "      \"duration\": {{ \"kind\": \"timed\", \"expires_at_secs\": {expires_at_secs} }},"
            );
        }
        GrantDuration::Dated { expires_at_secs } => {
            let _ = writeln!(
                out,
                "      \"duration\": {{ \"kind\": \"dated\", \"expires_at_secs\": {expires_at_secs} }},"
            );
        }
        GrantDuration::Permanent => {
            out.push_str("      \"duration\": { \"kind\": \"permanent\" },\n");
        }
    }
}

fn parse_access_policy_json(raw: &str) -> Result<InMemoryAccessPolicyStore, MvpError> {
    let root = parse_json(raw)
        .map_err(|err| MvpError::Storage(format!("invalid access policy JSON: {err}")))?;

    let version_val = root.get("schema_version").ok_or_else(|| {
        MvpError::Storage("access policy JSON missing required `schema_version`".to_string())
    })?;
    let version = match version_val {
        JsonValue::Number(num) => num.parse::<u32>().map_err(|_| {
            MvpError::Storage(format!(
                "access policy JSON has invalid `schema_version`: {num}"
            ))
        })?,
        _ => {
            return Err(MvpError::Storage(
                "access policy JSON `schema_version` must be an integer".to_string(),
            ));
        }
    };
    if version != ACCESS_POLICY_SCHEMA_VERSION {
        return Err(MvpError::Storage(format!(
            "unsupported access policy schema_version {version}; expected {ACCESS_POLICY_SCHEMA_VERSION}"
        )));
    }

    let mut store = InMemoryAccessPolicyStore::new();

    let policies_arr = root
        .get("policies")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| {
            MvpError::Storage("access policy JSON missing `policies` array".to_string())
        })?;
    for (idx, item) in policies_arr.iter().enumerate() {
        let policy = parse_policy_item(item, idx)?;
        store.upsert_policy(policy)?;
    }

    let people_arr = root
        .get("people")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| {
            MvpError::Storage("access policy JSON missing `people` array".to_string())
        })?;
    for (idx, item) in people_arr.iter().enumerate() {
        let person = parse_person_item(item, idx)?;
        store.upsert_person(person)?;
    }

    let groups_arr = root
        .get("groups")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| {
            MvpError::Storage("access policy JSON missing `groups` array".to_string())
        })?;
    for (idx, item) in groups_arr.iter().enumerate() {
        let group = parse_group_item(item, idx)?;
        store.upsert_group(group)?;
    }

    Ok(store)
}

fn parse_policy_item(item: &JsonValue, idx: usize) -> Result<PeerAccessPolicy, MvpError> {
    let ctx = format!("policies[{idx}]");
    let device_id = req_str(item, "device_id", &ctx)?;
    let person_id = opt_str(item, "person_id", &ctx)?;
    let role_str = req_str(item, "role", &ctx)?;
    let role = Role::parse(&role_str)
        .map_err(|err| MvpError::Storage(format!("{ctx} invalid role: {err}")))?;
    let preset_str = req_str(item, "preset", &ctx)?;
    let preset = PermissionPreset::parse(&preset_str)
        .map_err(|err| MvpError::Storage(format!("{ctx} invalid preset: {err}")))?;
    let collection_str = req_str(item, "collection", &ctx)?;
    let collection = DeviceCollectionKind::parse(&collection_str)
        .map_err(|err| MvpError::Storage(format!("{ctx} invalid collection: {err}")))?;

    let cap_names = req_str_array(item, "capabilities", &ctx)?;
    let mut capabilities = AccessCapabilities::empty();
    for cap_name in cap_names {
        let cap = AccessCapability::parse(&cap_name)
            .map_err(|err| MvpError::Storage(format!("{ctx} invalid capability: {err}")))?;
        capabilities.insert(cap);
    }

    let allowed_app_ids = req_str_array(item, "allowed_app_ids", &ctx)?;

    let folders_arr = item
        .get("shared_folders")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| MvpError::Storage(format!("{ctx} missing `shared_folders` array")))?;
    let mut shared_folders = Vec::with_capacity(folders_arr.len());
    for (f_idx, f_item) in folders_arr.iter().enumerate() {
        let f_ctx = format!("{ctx}.shared_folders[{f_idx}]");
        let id = req_str(f_item, "id", &f_ctx)?;
        let host_path = req_str(f_item, "host_path", &f_ctx)?;
        let read_write = f_item
            .get("read_write")
            .and_then(JsonValue::as_bool)
            .ok_or_else(|| MvpError::Storage(format!("{f_ctx} missing boolean `read_write`")))?;
        let expires_at_secs = opt_u64(f_item, "expires_at_secs", &f_ctx)?;
        shared_folders.push(SharedFolderGrant {
            id,
            host_path,
            read_write,
            expires_at_secs,
        });
    }

    let duration_obj = item
        .get("duration")
        .ok_or_else(|| MvpError::Storage(format!("{ctx} missing `duration` object")))?;
    let duration = parse_duration_obj(duration_obj, &ctx)?;

    let blocked = item
        .get("blocked")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    let revoked = item
        .get("revoked")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);

    Ok(PeerAccessPolicy {
        device_id,
        person_id,
        role,
        preset,
        collection,
        capabilities,
        allowed_app_ids,
        shared_folders,
        duration,
        blocked,
        revoked,
    })
}

fn parse_duration_obj(obj: &JsonValue, ctx: &str) -> Result<GrantDuration, MvpError> {
    let d_ctx = format!("{ctx}.duration");
    let kind = req_str(obj, "kind", &d_ctx)?;
    match kind.as_str() {
        "single_connection" => Ok(GrantDuration::SingleConnection),
        "timed" => {
            let expires_at_secs = req_u64(obj, "expires_at_secs", &d_ctx)?;
            Ok(GrantDuration::Timed { expires_at_secs })
        }
        "dated" => {
            let expires_at_secs = req_u64(obj, "expires_at_secs", &d_ctx)?;
            Ok(GrantDuration::Dated { expires_at_secs })
        }
        "permanent" => Ok(GrantDuration::Permanent),
        other => Err(MvpError::Storage(format!(
            "{d_ctx} has unknown duration kind `{other}`"
        ))),
    }
}

fn parse_person_item(item: &JsonValue, idx: usize) -> Result<PersonRecord, MvpError> {
    let ctx = format!("people[{idx}]");
    let person_id = req_str(item, "person_id", &ctx)?;
    let display_name = req_str(item, "display_name", &ctx)?;
    let role_str = req_str(item, "role", &ctx)?;
    let role = Role::parse(&role_str)
        .map_err(|err| MvpError::Storage(format!("{ctx} invalid role: {err}")))?;
    let approved_device_ids = req_str_array(item, "approved_device_ids", &ctx)?;
    Ok(PersonRecord {
        person_id,
        display_name,
        role,
        approved_device_ids,
    })
}

fn parse_group_item(item: &JsonValue, idx: usize) -> Result<DeviceGroup, MvpError> {
    let ctx = format!("groups[{idx}]");
    let group_id = req_str(item, "group_id", &ctx)?;
    let name = req_str(item, "name", &ctx)?;
    let icon = opt_str(item, "icon", &ctx)?;
    let member_device_ids = req_str_array(item, "member_device_ids", &ctx)?;
    Ok(DeviceGroup {
        group_id,
        name,
        icon,
        member_device_ids,
    })
}

fn req_str(obj: &JsonValue, field: &str, ctx: &str) -> Result<String, MvpError> {
    obj.get(field)
        .and_then(JsonValue::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| MvpError::Storage(format!("{ctx} missing string `{field}`")))
}

fn opt_str(obj: &JsonValue, field: &str, ctx: &str) -> Result<Option<String>, MvpError> {
    match obj.get(field) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(MvpError::Storage(format!(
            "{ctx} field `{field}` must be string or null"
        ))),
    }
}

fn req_str_array(obj: &JsonValue, field: &str, ctx: &str) -> Result<Vec<String>, MvpError> {
    let arr = obj
        .get(field)
        .and_then(JsonValue::as_array)
        .ok_or_else(|| MvpError::Storage(format!("{ctx} missing string array `{field}`")))?;
    let mut out = Vec::with_capacity(arr.len());
    for (idx, val) in arr.iter().enumerate() {
        let s = val.as_str().ok_or_else(|| {
            MvpError::Storage(format!("{ctx}.{field}[{idx}] must be a JSON string"))
        })?;
        out.push(s.to_string());
    }
    Ok(out)
}

fn req_u64(obj: &JsonValue, field: &str, ctx: &str) -> Result<u64, MvpError> {
    match obj.get(field) {
        Some(JsonValue::Number(num)) => num
            .parse::<u64>()
            .map_err(|_| MvpError::Storage(format!("{ctx} field `{field}` is not a valid u64"))),
        _ => Err(MvpError::Storage(format!(
            "{ctx} missing numeric `{field}`"
        ))),
    }
}

fn opt_u64(obj: &JsonValue, field: &str, ctx: &str) -> Result<Option<u64>, MvpError> {
    match obj.get(field) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Number(num)) => num
            .parse::<u64>()
            .map(Some)
            .map_err(|_| MvpError::Storage(format!("{ctx} field `{field}` is not a valid u64"))),
        Some(_) => Err(MvpError::Storage(format!(
            "{ctx} field `{field}` must be integer or null"
        ))),
    }
}
