//! Paired device trust store, per-device permissions, and instant revocation.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::fs;
use std::path::{Path, PathBuf};

use quickmote_probe::sanitize::{parse_json, JsonValue};
use quickmote_protocol::FeatureFlags;

use crate::error::MvpError;
use crate::identity::{json_escape, write_file_atomic_secure, DeviceFingerprint, FileLockGuard};

const TRUST_STORE_SCHEMA_VERSION: u32 = 1;

/// Per-device access control bitmask managed by the Quickmote host owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct DevicePermissions(u32);

impl DevicePermissions {
    /// Permission to view the remote desktop video stream.
    pub const VIEW: Self = Self(1 << 0);
    /// Permission to inject mouse, keyboard, and trackpad input.
    pub const CONTROL: Self = Self(1 << 1);
    /// Permission to synchronize clipboard text with the host.
    pub const CLIPBOARD: Self = Self(1 << 2);
    /// Permission to transfer files to/from the host (post-MVP 0.2).
    pub const FILE_TRANSFER: Self = Self(1 << 3);
    /// Permission to receive remote audio from the host (post-MVP 0.2).
    pub const AUDIO: Self = Self(1 << 4);
    /// Permission to restart the host or host service.
    pub const RESTART: Self = Self(1 << 5);
    /// Permission to wake the host via Wake-on-LAN (post-MVP 0.3).
    pub const WAKE: Self = Self(1 << 6);

    /// Returns an empty permission mask granting no capabilities.
    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Constructs a [`DevicePermissions`] bitmask from raw `u32` bits.
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    /// Returns the raw `u32` representation of this permission mask.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Returns `true` when all permission bits in `other` are present in `self`.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns the union (`self | other`) of two permission sets.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns the intersection (`self & other`) of two permission sets.
    #[must_use]
    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// Returns `self` with all bits from `other` cleared.
    #[must_use]
    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// Default permissions granted to newly paired devices in the MVP (`VIEW | CONTROL | CLIPBOARD`).
    #[must_use]
    pub const fn mvp_default() -> Self {
        Self(Self::VIEW.0 | Self::CONTROL.0 | Self::CLIPBOARD.0)
    }

    /// View-only permissions (`VIEW` without input control or clipboard access).
    #[must_use]
    pub const fn view_only() -> Self {
        Self::VIEW
    }

    /// Returns all defined permission flags combined.
    #[must_use]
    pub const fn all_known() -> Self {
        Self(
            Self::VIEW.0
                | Self::CONTROL.0
                | Self::CLIPBOARD.0
                | Self::FILE_TRANSFER.0
                | Self::AUDIO.0
                | Self::RESTART.0
                | Self::WAKE.0,
        )
    }

    /// Masks protocol-level [`FeatureFlags`] requested by a peer according to this device's
    /// granted permissions.
    ///
    /// - Missing [`Self::VIEW`] yields [`FeatureFlags::empty`].
    /// - Missing [`Self::CONTROL`] strips [`FeatureFlags::INPUT_CONTROL`] and
    ///   [`FeatureFlags::TOUCHPAD_MULTITOUCH`].
    /// - Missing [`Self::CLIPBOARD`] strips [`FeatureFlags::CLIPBOARD_TEXT`].
    /// - Missing [`Self::FILE_TRANSFER`] strips [`FeatureFlags::FILE_TRANSFER`].
    #[must_use]
    pub const fn mask_protocol_features(self, requested: FeatureFlags) -> FeatureFlags {
        if !self.contains(Self::VIEW) {
            return FeatureFlags::empty();
        }
        let mut bits = requested.bits();
        if !self.contains(Self::CONTROL) {
            bits &=
                !(FeatureFlags::INPUT_CONTROL.bits() | FeatureFlags::TOUCHPAD_MULTITOUCH.bits());
        }
        if !self.contains(Self::CLIPBOARD) {
            bits &= !FeatureFlags::CLIPBOARD_TEXT.bits();
        }
        if !self.contains(Self::FILE_TRANSFER) {
            bits &= !FeatureFlags::FILE_TRANSFER.bits();
        }
        FeatureFlags::from_bits(bits)
    }

    /// Parses a comma-separated list of permission names (e.g. `"view,control,clipboard"`).
    ///
    /// Supported tokens (case-insensitive): `view`, `control`, `clipboard`, `file_transfer`
    /// (`file-transfer`, `files`), `audio`, `restart`, `wake`, `none`, `all`, `default`
    /// (`mvp_default`).
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::InvalidInput`] if the list is empty or contains an unrecognized token.
    pub fn parse_list(raw: &str) -> Result<Self, MvpError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(MvpError::InvalidInput(
                "permission list must not be empty".to_string(),
            ));
        }

        let mut perms = Self::empty();
        let mut token_count = 0usize;
        for part in trimmed.split(',') {
            let token = part.trim().to_ascii_lowercase();
            if token.is_empty() {
                return Err(MvpError::InvalidInput(
                    "permission list contains an empty item".to_string(),
                ));
            }
            token_count += 1;
            match token.as_str() {
                "view" => perms = perms.union(Self::VIEW),
                "control" => perms = perms.union(Self::CONTROL),
                "clipboard" => perms = perms.union(Self::CLIPBOARD),
                "file_transfer" | "file-transfer" | "files" => {
                    perms = perms.union(Self::FILE_TRANSFER);
                }
                "audio" => perms = perms.union(Self::AUDIO),
                "restart" => perms = perms.union(Self::RESTART),
                "wake" => perms = perms.union(Self::WAKE),
                "none" => {}
                "all" => perms = perms.union(Self::all_known()),
                "default" | "mvp_default" | "mvp-default" => {
                    perms = perms.union(Self::mvp_default());
                }
                other => {
                    return Err(MvpError::InvalidInput(format!(
                        "unknown permission `{other}`"
                    )));
                }
            }
        }

        if token_count == 0 {
            return Err(MvpError::InvalidInput(
                "permission list must not be empty".to_string(),
            ));
        }
        Ok(perms)
    }

    /// Returns canonical lowercase names for every granted permission flag in bit order.
    #[must_use]
    pub fn names(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.contains(Self::VIEW) {
            out.push("view");
        }
        if self.contains(Self::CONTROL) {
            out.push("control");
        }
        if self.contains(Self::CLIPBOARD) {
            out.push("clipboard");
        }
        if self.contains(Self::FILE_TRANSFER) {
            out.push("file_transfer");
        }
        if self.contains(Self::AUDIO) {
            out.push("audio");
        }
        if self.contains(Self::RESTART) {
            out.push("restart");
        }
        if self.contains(Self::WAKE) {
            out.push("wake");
        }
        out
    }
}

impl fmt::Display for DevicePermissions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names = self.names();
        if names.is_empty() {
            f.write_str("none")
        } else {
            f.write_str(&names.join(","))
        }
    }
}

/// Persistent trust record for a paired Quickmote device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedDevice {
    /// Stable device identifier.
    pub device_id: String,
    /// Human-readable device display name.
    pub name: String,
    /// Pinned SHA-256 certificate fingerprint.
    pub fingerprint: DeviceFingerprint,
    /// Optional last-known or manually configured Tailscale address (`ip` or `ip:port`).
    pub address: Option<String>,
    /// Whether the user pinned this device to favorites.
    pub favorite: bool,
    /// Granted per-device permissions.
    pub permissions: DevicePermissions,
    /// Timestamp (Unix seconds) when pairing was established.
    pub paired_at_secs: u64,
    /// Optional timestamp (Unix seconds) when this peer was last seen online.
    pub last_seen_secs: Option<u64>,
    /// Whether trust has been revoked by the host owner.
    pub revoked: bool,
}

/// Result of authorizing an incoming peer connection against the trust store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedPeer {
    /// Matching active paired device record.
    pub device: PairedDevice,
    /// Protocol feature flags after masking by the device's [`DevicePermissions`].
    pub effective_features: FeatureFlags,
}

/// Abstraction over paired device trust storage (in-memory or persisted to disk).
pub trait TrustStore {
    /// Inserts or updates a [`PairedDevice`] record.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::InvalidInput`] for blank `device_id` or `name`, or [`MvpError::Storage`]
    /// if persistence fails.
    fn upsert_device(&mut self, device: PairedDevice) -> Result<(), MvpError>;

    /// Looks up a paired device by its stable `device_id`.
    fn get_by_id(&self, device_id: &str) -> Option<&PairedDevice>;

    /// Looks up a paired device by its SHA-256 certificate fingerprint.
    fn get_by_fingerprint(&self, fp: &DeviceFingerprint) -> Option<&PairedDevice>;

    /// Looks up a paired device by display name (case-insensitive, preferring active devices).
    fn get_by_name(&self, name: &str) -> Option<&PairedDevice>;

    /// Returns all non-revoked paired devices in deterministic order (favorites first, then name).
    fn list_active(&self) -> Vec<&PairedDevice>;

    /// Returns all paired devices including revoked records in deterministic order.
    fn list_all(&self) -> Vec<&PairedDevice>;

    /// Updates permissions for an existing device.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Unauthorized`] if `device_id` is unknown or [`MvpError::Storage`] on
    /// persistence failure.
    fn set_permissions(
        &mut self,
        device_id: &str,
        perms: DevicePermissions,
    ) -> Result<PairedDevice, MvpError>;

    /// Updates the favorite status of an existing device.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Unauthorized`] if `device_id` is unknown or [`MvpError::Storage`] on
    /// persistence failure.
    fn set_favorite(&mut self, device_id: &str, favorite: bool) -> Result<PairedDevice, MvpError>;

    /// Immediately revokes trust for `device_id`, terminating its authorization.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Unauthorized`] if `device_id` is unknown or [`MvpError::Storage`] on
    /// persistence failure.
    fn revoke(&mut self, device_id: &str) -> Result<PairedDevice, MvpError>;

    /// Authorizes a peer certificate fingerprint for a connection requesting `requested` features.
    ///
    /// Unpaired fingerprints, revoked devices, and devices lacking [`DevicePermissions::VIEW`] are
    /// always rejected with [`MvpError::Unauthorized`]. Tailscale network membership alone grants
    /// no access.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Unauthorized`] when the peer is unknown, revoked, or lacks `VIEW`.
    fn authorize_connection(
        &self,
        fp: &DeviceFingerprint,
        requested: FeatureFlags,
    ) -> Result<AuthorizedPeer, MvpError>;
}

/// In-memory [`TrustStore`] implementation suitable for ephemeral mode and deterministic tests.
#[derive(Debug, Clone, Default)]
pub struct InMemoryTrustStore {
    devices: BTreeMap<String, PairedDevice>,
}

impl InMemoryTrustStore {
    /// Creates an empty [`InMemoryTrustStore`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl TrustStore for InMemoryTrustStore {
    fn upsert_device(&mut self, device: PairedDevice) -> Result<(), MvpError> {
        if device.device_id.trim().is_empty() {
            return Err(MvpError::InvalidInput(
                "paired device_id must not be empty".to_string(),
            ));
        }
        if device.name.trim().is_empty() {
            return Err(MvpError::InvalidInput(
                "paired device name must not be empty".to_string(),
            ));
        }

        // Keep certificate fingerprints unique across records.
        let duplicate_ids: Vec<String> = self
            .devices
            .iter()
            .filter(|(id, existing)| {
                *id != &device.device_id && existing.fingerprint == device.fingerprint
            })
            .map(|(id, _)| id.clone())
            .collect();
        for old_id in duplicate_ids {
            self.devices.remove(&old_id);
        }

        self.devices.insert(device.device_id.clone(), device);
        Ok(())
    }

    fn get_by_id(&self, device_id: &str) -> Option<&PairedDevice> {
        self.devices.get(device_id)
    }

    fn get_by_fingerprint(&self, fp: &DeviceFingerprint) -> Option<&PairedDevice> {
        self.devices.values().find(|dev| &dev.fingerprint == fp)
    }

    fn get_by_name(&self, name: &str) -> Option<&PairedDevice> {
        let needle = name.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return None;
        }
        let active_match = self
            .devices
            .values()
            .find(|dev| !dev.revoked && dev.name.trim().to_ascii_lowercase() == needle);
        active_match.or_else(|| {
            self.devices
                .values()
                .find(|dev| dev.name.trim().to_ascii_lowercase() == needle)
        })
    }

    fn list_active(&self) -> Vec<&PairedDevice> {
        let mut out: Vec<&PairedDevice> =
            self.devices.values().filter(|dev| !dev.revoked).collect();
        sort_devices(&mut out);
        out
    }

    fn list_all(&self) -> Vec<&PairedDevice> {
        let mut out: Vec<&PairedDevice> = self.devices.values().collect();
        sort_devices(&mut out);
        out
    }

    fn set_permissions(
        &mut self,
        device_id: &str,
        perms: DevicePermissions,
    ) -> Result<PairedDevice, MvpError> {
        let dev = self.devices.get_mut(device_id).ok_or_else(|| {
            MvpError::Unauthorized(format!("unknown paired device `{device_id}`"))
        })?;
        dev.permissions = perms;
        Ok(dev.clone())
    }

    fn set_favorite(&mut self, device_id: &str, favorite: bool) -> Result<PairedDevice, MvpError> {
        let dev = self.devices.get_mut(device_id).ok_or_else(|| {
            MvpError::Unauthorized(format!("unknown paired device `{device_id}`"))
        })?;
        dev.favorite = favorite;
        Ok(dev.clone())
    }

    fn revoke(&mut self, device_id: &str) -> Result<PairedDevice, MvpError> {
        let dev = self.devices.get_mut(device_id).ok_or_else(|| {
            MvpError::Unauthorized(format!("unknown paired device `{device_id}`"))
        })?;
        dev.revoked = true;
        Ok(dev.clone())
    }

    fn authorize_connection(
        &self,
        fp: &DeviceFingerprint,
        requested: FeatureFlags,
    ) -> Result<AuthorizedPeer, MvpError> {
        let Some(device) = self.get_by_fingerprint(fp) else {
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
        if !device.permissions.contains(DevicePermissions::VIEW) {
            return Err(MvpError::Unauthorized(format!(
                "device `{}` does not have `view` permission",
                device.device_id
            )));
        }

        let effective_features = device.permissions.mask_protocol_features(requested);
        Ok(AuthorizedPeer {
            device: device.clone(),
            effective_features,
        })
    }
}

/// File-backed [`TrustStore`] persisting paired devices atomically as deterministic JSON (`0600`).
#[derive(Debug, Clone)]
pub struct FileTrustStore {
    path: PathBuf,
    inner: InMemoryTrustStore,
}

impl FileTrustStore {
    /// Opens an existing trust store file at `path` or initializes an empty store if absent.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Storage`] when an existing file cannot be read or parsed, or
    /// [`MvpError::Identity`] / [`MvpError::InvalidInput`] if stored records are malformed.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, MvpError> {
        let path = path.into();
        let inner = if path.exists() {
            let _lock = FileLockGuard::acquire_shared(&path)?;
            Self::load_from_disk(&path)?
        } else {
            InMemoryTrustStore::new()
        };
        Ok(Self { path, inner })
    }

    /// Reloads the in-memory view of the trust store from disk under a shared advisory lock.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Storage`] if the file cannot be read or parsed.
    pub fn reload(&mut self) -> Result<(), MvpError> {
        if self.path.exists() {
            let _lock = FileLockGuard::acquire_shared(&self.path)?;
            self.inner = Self::load_from_disk(&self.path)?;
        } else {
            self.inner = InMemoryTrustStore::new();
        }
        Ok(())
    }

    /// Returns the filesystem path where this trust store is persisted.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn load_from_disk(path: &Path) -> Result<InMemoryTrustStore, MvpError> {
        let mut inner = InMemoryTrustStore::new();
        if path.exists() {
            let raw = fs::read_to_string(path).map_err(|err| {
                MvpError::Storage(format!("failed to read trust store file: {err}"))
            })?;
            let devices = parse_trust_store_json(&raw)?;
            for device in devices {
                inner.upsert_device(device)?;
            }
        }
        Ok(inner)
    }

    fn persist_store(path: &Path, store: &InMemoryTrustStore) -> Result<(), MvpError> {
        let json = serialize_trust_store_json(&store.devices);
        write_file_atomic_secure(path, json.as_bytes())
    }

    fn mutate_locked<T>(
        &mut self,
        f: impl FnOnce(&mut InMemoryTrustStore) -> Result<T, MvpError>,
    ) -> Result<T, MvpError> {
        let _lock = FileLockGuard::acquire_exclusive(&self.path)?;
        let mut working = Self::load_from_disk(&self.path)?;
        let result = f(&mut working)?;
        Self::persist_store(&self.path, &working)?;
        self.inner = working;
        Ok(result)
    }
}

impl TrustStore for FileTrustStore {
    fn upsert_device(&mut self, device: PairedDevice) -> Result<(), MvpError> {
        self.mutate_locked(|store| store.upsert_device(device))
    }

    fn get_by_id(&self, device_id: &str) -> Option<&PairedDevice> {
        self.inner.get_by_id(device_id)
    }

    fn get_by_fingerprint(&self, fp: &DeviceFingerprint) -> Option<&PairedDevice> {
        self.inner.get_by_fingerprint(fp)
    }

    fn get_by_name(&self, name: &str) -> Option<&PairedDevice> {
        self.inner.get_by_name(name)
    }

    fn list_active(&self) -> Vec<&PairedDevice> {
        self.inner.list_active()
    }

    fn list_all(&self) -> Vec<&PairedDevice> {
        self.inner.list_all()
    }

    fn set_permissions(
        &mut self,
        device_id: &str,
        perms: DevicePermissions,
    ) -> Result<PairedDevice, MvpError> {
        self.mutate_locked(|store| store.set_permissions(device_id, perms))
    }

    fn set_favorite(&mut self, device_id: &str, favorite: bool) -> Result<PairedDevice, MvpError> {
        self.mutate_locked(|store| store.set_favorite(device_id, favorite))
    }

    fn revoke(&mut self, device_id: &str) -> Result<PairedDevice, MvpError> {
        self.mutate_locked(|store| store.revoke(device_id))
    }

    fn authorize_connection(
        &self,
        fp: &DeviceFingerprint,
        requested: FeatureFlags,
    ) -> Result<AuthorizedPeer, MvpError> {
        self.inner.authorize_connection(fp, requested)
    }
}

fn sort_devices(devices: &mut Vec<&PairedDevice>) {
    devices.sort_by(|a, b| {
        b.favorite
            .cmp(&a.favorite)
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| a.device_id.cmp(&b.device_id))
    });
}

fn serialize_trust_store_json(devices: &BTreeMap<String, PairedDevice>) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    let _ = writeln!(out, "  \"schema_version\": {TRUST_STORE_SCHEMA_VERSION},");
    out.push_str("  \"devices\": [");
    if devices.is_empty() {
        out.push_str("]\n");
    } else {
        out.push('\n');
        let total = devices.len();
        for (idx, dev) in devices.values().enumerate() {
            out.push_str("    {\n");
            let _ = writeln!(out, "      \"device_id\": {},", json_escape(&dev.device_id));
            let _ = writeln!(out, "      \"name\": {},", json_escape(&dev.name));
            let _ = writeln!(
                out,
                "      \"fingerprint\": {},",
                json_escape(&dev.fingerprint.to_hex_colon())
            );
            match &dev.address {
                Some(addr) => {
                    let _ = writeln!(out, "      \"address\": {},", json_escape(addr));
                }
                None => {
                    out.push_str("      \"address\": null,\n");
                }
            }
            let _ = writeln!(out, "      \"favorite\": {},", dev.favorite);
            let _ = writeln!(
                out,
                "      \"permissions_bits\": {},",
                dev.permissions.bits()
            );
            let _ = writeln!(out, "      \"paired_at_secs\": {},", dev.paired_at_secs);
            match dev.last_seen_secs {
                Some(ts) => {
                    let _ = writeln!(out, "      \"last_seen_secs\": {ts},");
                }
                None => {
                    out.push_str("      \"last_seen_secs\": null,\n");
                }
            }
            let _ = writeln!(out, "      \"revoked\": {}", dev.revoked);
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

fn parse_trust_store_json(raw: &str) -> Result<Vec<PairedDevice>, MvpError> {
    let root = parse_json(raw)
        .map_err(|err| MvpError::Storage(format!("invalid trust store JSON: {err}")))?;
    if let Some(version_val) = root.get("schema_version") {
        let version = match version_val {
            JsonValue::Number(num) => num.parse::<u32>().map_err(|_| {
                MvpError::Storage(format!(
                    "trust store JSON has invalid `schema_version`: {num}"
                ))
            })?,
            _ => {
                return Err(MvpError::Storage(
                    "trust store JSON `schema_version` must be an integer".to_string(),
                ));
            }
        };
        if version != TRUST_STORE_SCHEMA_VERSION {
            return Err(MvpError::Storage(format!(
                "unsupported trust store schema_version {version}; expected {TRUST_STORE_SCHEMA_VERSION}"
            )));
        }
    }
    let devices_arr = root
        .get("devices")
        .and_then(|v| v.as_array())
        .ok_or_else(|| MvpError::Storage("trust store JSON missing `devices` array".to_string()))?;

    let mut devices = Vec::with_capacity(devices_arr.len());
    for (idx, item) in devices_arr.iter().enumerate() {
        let device_id = required_string(item, "device_id", idx)?;
        let name = required_string(item, "name", idx)?;
        let fp_str = required_string(item, "fingerprint", idx)?;
        let fingerprint = DeviceFingerprint::parse_hex(&fp_str)?;
        let address = optional_string(item, "address", idx)?;
        let favorite = item
            .get("favorite")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let perm_bits = required_u64(item, "permissions_bits", idx)?;
        let permissions = u32::try_from(perm_bits)
            .map(DevicePermissions::from_bits)
            .map_err(|_| {
                MvpError::Storage(format!("device[{idx}] has out-of-range `permissions_bits`"))
            })?;
        let paired_at_secs = required_u64(item, "paired_at_secs", idx)?;
        let last_seen_secs = optional_u64(item, "last_seen_secs", idx)?;
        let revoked = item
            .get("revoked")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        devices.push(PairedDevice {
            device_id,
            name,
            fingerprint,
            address,
            favorite,
            permissions,
            paired_at_secs,
            last_seen_secs,
            revoked,
        });
    }

    Ok(devices)
}

fn required_string(obj: &JsonValue, field: &str, idx: usize) -> Result<String, MvpError> {
    obj.get(field)
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned)
        .ok_or_else(|| MvpError::Storage(format!("device[{idx}] missing string `{field}`")))
}

fn optional_string(obj: &JsonValue, field: &str, idx: usize) -> Result<Option<String>, MvpError> {
    match obj.get(field) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(MvpError::Storage(format!(
            "device[{idx}] field `{field}` must be string or null"
        ))),
    }
}

fn required_u64(obj: &JsonValue, field: &str, idx: usize) -> Result<u64, MvpError> {
    match obj.get(field) {
        Some(JsonValue::Number(num)) => num.parse::<u64>().map_err(|_| {
            MvpError::Storage(format!("device[{idx}] field `{field}` is not a valid u64"))
        }),
        _ => Err(MvpError::Storage(format!(
            "device[{idx}] missing numeric `{field}`"
        ))),
    }
}

fn optional_u64(obj: &JsonValue, field: &str, idx: usize) -> Result<Option<u64>, MvpError> {
    match obj.get(field) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Number(num)) => num.parse::<u64>().map(Some).map_err(|_| {
            MvpError::Storage(format!("device[{idx}] field `{field}` is not a valid u64"))
        }),
        Some(_) => Err(MvpError::Storage(format!(
            "device[{idx}] field `{field}` must be integer or null"
        ))),
    }
}
