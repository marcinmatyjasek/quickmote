//! Persistent and portable device cryptographic identity storage.

use std::fmt::{self, Write as _};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use quickmote_probe::sanitize::parse_json;
use sha2::{Digest, Sha256};

use crate::error::MvpError;

const IDENTITY_META_FILE: &str = "identity.json";
const IDENTITY_CERT_FILE: &str = "identity.cert.der";
const IDENTITY_KEY_FILE: &str = "identity.key.der";
const IDENTITY_SCHEMA_VERSION: u32 = 1;

/// SHA-256 fingerprint of a device's DER-encoded X.509 leaf certificate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceFingerprint([u8; 32]);

impl DeviceFingerprint {
    /// Computes the SHA-256 fingerprint of a DER-encoded X.509 certificate.
    #[must_use]
    pub fn from_der(der: &[u8]) -> Self {
        let digest = Sha256::digest(der);
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(&digest);
        Self(bytes)
    }

    /// Returns the raw 32-byte SHA-256 digest.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Formats the fingerprint as lowercase colon-separated hexadecimal pairs (`aa:bb:...`).
    #[must_use]
    pub fn to_hex_colon(&self) -> String {
        let mut out = String::with_capacity(32 * 2 + 31);
        for (idx, byte) in self.0.iter().enumerate() {
            if idx > 0 {
                out.push(':');
            }
            let _ = write!(out, "{byte:02x}");
        }
        out
    }

    /// Formats the fingerprint as a 64-character lowercase hexadecimal string without delimiters.
    #[must_use]
    pub fn to_hex_plain(&self) -> String {
        let mut out = String::with_capacity(64);
        for byte in self.0 {
            let _ = write!(out, "{byte:02x}");
        }
        out
    }

    /// Parses a SHA-256 fingerprint from colon-separated (`aa:bb:...`) or plain 64-character
    /// hexadecimal text (case-insensitive).
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Identity`] when the input is empty, has the wrong length, has malformed
    /// colon separators, or contains non-hexadecimal characters.
    pub fn parse_hex(s: &str) -> Result<Self, MvpError> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err(MvpError::Identity(
                "fingerprint string must not be empty".to_string(),
            ));
        }

        let mut bytes = [0u8; 32];
        if trimmed.contains(':') {
            let parts: Vec<&str> = trimmed.split(':').collect();
            if parts.len() != 32 {
                return Err(MvpError::Identity(format!(
                    "expected 32 colon-separated hex octets, got {}",
                    parts.len()
                )));
            }
            for (idx, part) in parts.iter().enumerate() {
                if part.len() != 2 {
                    return Err(MvpError::Identity(format!(
                        "octet {idx} must be 2 hex characters, got `{part}`"
                    )));
                }
                bytes[idx] = u8::from_str_radix(part, 16).map_err(|_| {
                    MvpError::Identity(format!("octet {idx} contains invalid hex `{part}`"))
                })?;
            }
        } else {
            if trimmed.len() != 64 {
                return Err(MvpError::Identity(format!(
                    "expected 64 plain hex characters, got {}",
                    trimmed.len()
                )));
            }
            let (pairs, _) = trimmed.as_bytes().as_chunks::<2>();
            for (idx, chunk) in pairs.iter().enumerate() {
                let pair = std::str::from_utf8(chunk).map_err(|_| {
                    MvpError::Identity("fingerprint contains non-ASCII bytes".to_string())
                })?;
                bytes[idx] = u8::from_str_radix(pair, 16).map_err(|_| {
                    MvpError::Identity(format!("byte {idx} contains invalid hex `{pair}`"))
                })?;
            }
        }

        Ok(Self(bytes))
    }
}

impl fmt::Display for DeviceFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex_colon())
    }
}

/// Self-signed X.509 cryptographic identity for a Quickmote host or client device.
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceIdentity {
    /// Stable device identifier derived from the certificate fingerprint.
    pub device_id: String,
    /// Human-readable device display name.
    pub device_name: String,
    /// DER-encoded self-signed X.509 leaf certificate.
    pub cert_der: Vec<u8>,
    /// DER-encoded PKCS#8 private key matching `cert_der`.
    pub key_der: Vec<u8>,
    /// SHA-256 fingerprint of `cert_der`.
    pub fingerprint: DeviceFingerprint,
    /// Whether this identity is persisted on disk (`false` in ephemeral portable mode).
    pub persistent: bool,
}

impl fmt::Debug for DeviceIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceIdentity")
            .field("device_id", &self.device_id)
            .field("device_name", &self.device_name)
            .field("fingerprint", &self.fingerprint)
            .field("cert_der_len", &self.cert_der.len())
            .field("key_der_len", &self.key_der.len())
            .field("persistent", &self.persistent)
            .finish()
    }
}

/// Storage persistence policy for a Quickmote device identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageMode {
    /// Installed host or client persisting identity files in `dir`.
    Persistent {
        /// Directory where identity metadata, certificate, and private key are stored.
        dir: PathBuf,
    },
    /// Portable client mode keeping credentials strictly in memory with zero disk writes.
    PortableEphemeral,
    /// Portable client mode where the user opted to remember pairing state in `dir`.
    PortableRemember {
        /// Directory where portable remembered identity files are stored.
        dir: PathBuf,
    },
}

/// Loads an existing persistent device identity from `dir` without creating or modifying any files.
///
/// Returns `Ok(None)` when no identity files exist in `dir`. Returns an error if only a partial
/// subset of identity files exists or if the stored certificate/metadata fails integrity checks.
///
/// # Errors
///
/// Returns [`MvpError::Storage`] on partial state or filesystem/parsing errors, or
/// [`MvpError::Identity`] if the stored certificate fingerprint does not match its metadata.
pub fn load_existing_identity(dir: &Path) -> Result<Option<DeviceIdentity>, MvpError> {
    let meta_path = dir.join(IDENTITY_META_FILE);
    let cert_path = dir.join(IDENTITY_CERT_FILE);
    let key_path = dir.join(IDENTITY_KEY_FILE);

    let meta_exists = meta_path.exists();
    let cert_exists = cert_path.exists();
    let key_exists = key_path.exists();

    if !meta_exists && !cert_exists && !key_exists {
        return Ok(None);
    }
    if !(meta_exists && cert_exists && key_exists) {
        return Err(MvpError::Storage(
            "incomplete identity files found on disk; refusing to load partial state".to_string(),
        ));
    }

    load_identity_from_dir(dir).map(Some)
}

/// Loads an existing device identity from disk or generates a new self-signed X.509 identity.
///
/// In [`StorageMode::PortableEphemeral`], a fresh in-memory identity is generated without touching
/// the filesystem. In [`StorageMode::Persistent`] and [`StorageMode::PortableRemember`], an
/// existing identity in `dir` is loaded and verified so the certificate fingerprint stays stable
/// across restarts; otherwise a new identity is generated and atomically written with `0700`
/// directory permissions and `0600` file permissions on Unix.
///
/// # Errors
///
/// Returns [`MvpError::InvalidInput`] if `device_name` is blank, [`MvpError::Identity`] if
/// certificate generation or stored fingerprint verification fails, or [`MvpError::Storage`] on
/// filesystem or metadata parsing failures.
pub fn load_or_create_identity(
    mode: &StorageMode,
    device_name: &str,
) -> Result<DeviceIdentity, MvpError> {
    let trimmed_name = device_name.trim();
    if trimmed_name.is_empty() {
        return Err(MvpError::InvalidInput(
            "device name must not be empty".to_string(),
        ));
    }

    match mode {
        StorageMode::PortableEphemeral => generate_identity(trimmed_name, false),
        StorageMode::Persistent { dir } | StorageMode::PortableRemember { dir } => {
            let meta_path = dir.join(IDENTITY_META_FILE);
            let cert_path = dir.join(IDENTITY_CERT_FILE);
            let key_path = dir.join(IDENTITY_KEY_FILE);

            let meta_exists = meta_path.exists();
            let cert_exists = cert_path.exists();
            let key_exists = key_path.exists();

            if meta_exists && cert_exists && key_exists {
                return load_identity_from_dir(dir);
            }
            if meta_exists || cert_exists || key_exists {
                return Err(MvpError::Storage(
                    "incomplete identity files found on disk; refusing to overwrite partial state"
                        .to_string(),
                ));
            }

            let identity = generate_identity(trimmed_name, true)?;
            save_identity_to_dir(dir, &identity)?;
            Ok(identity)
        }
    }
}

/// Returns the default Quickmote configuration directory for the current platform and environment.
///
/// Precedence:
/// 1. `QUICKMOTE_CONFIG_DIR`
/// 2. `XDG_CONFIG_HOME` + `/quickmote`
/// 3. macOS: `$HOME/Library/Application Support/Quickmote`; Linux/other Unix: `$HOME/.config/quickmote`
///
/// # Errors
///
/// Returns [`MvpError::Storage`] when none of the configuration or home environment variables are set.
pub fn default_config_dir() -> Result<PathBuf, MvpError> {
    let explicit = std::env::var("QUICKMOTE_CONFIG_DIR").ok();
    let xdg = std::env::var("XDG_CONFIG_HOME").ok();
    let home = std::env::var("HOME").ok();
    resolve_config_dir(
        explicit.as_deref(),
        xdg.as_deref(),
        home.as_deref(),
        cfg!(target_os = "macos"),
    )
}

/// Pure helper resolving the Quickmote configuration directory from environment variable values.
///
/// # Errors
///
/// Returns [`MvpError::Storage`] when no non-empty directory base is provided.
pub fn resolve_config_dir(
    quickmote_config_dir: Option<&str>,
    xdg_config_home: Option<&str>,
    home: Option<&str>,
    is_macos: bool,
) -> Result<PathBuf, MvpError> {
    if let Some(dir) = non_empty(quickmote_config_dir) {
        return Ok(PathBuf::from(dir));
    }
    if let Some(xdg) = non_empty(xdg_config_home) {
        return Ok(PathBuf::from(xdg).join("quickmote"));
    }
    if let Some(home_dir) = non_empty(home) {
        let base = PathBuf::from(home_dir);
        if is_macos {
            return Ok(base
                .join("Library")
                .join("Application Support")
                .join("Quickmote"));
        }
        return Ok(base.join(".config").join("quickmote"));
    }
    Err(MvpError::Storage(
        "could not determine configuration directory: QUICKMOTE_CONFIG_DIR, XDG_CONFIG_HOME, and HOME are unset".to_string(),
    ))
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

fn generate_identity(device_name: &str, persistent: bool) -> Result<DeviceIdentity, MvpError> {
    let san = sanitize_san_label(device_name);
    let certified_key = rcgen::generate_simple_self_signed(vec![san]).map_err(|err| {
        MvpError::Identity(format!("failed to generate self-signed certificate: {err}"))
    })?;

    let cert_der = certified_key.cert.der().to_vec();
    let key_der = certified_key.key_pair.serialize_der();
    let fingerprint = DeviceFingerprint::from_der(&cert_der);
    let device_id = derive_device_id(&fingerprint);

    Ok(DeviceIdentity {
        device_id,
        device_name: device_name.to_string(),
        cert_der,
        key_der,
        fingerprint,
        persistent,
    })
}

fn sanitize_san_label(device_name: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in device_name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !slug.is_empty() && !last_dash {
            slug.push('-');
            last_dash = true;
        }
        if slug.len() >= 48 {
            break;
        }
    }
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        "quickmote.local".to_string()
    } else {
        format!("{trimmed}.quickmote.local")
    }
}

fn derive_device_id(fingerprint: &DeviceFingerprint) -> String {
    let hex = fingerprint.to_hex_plain();
    format!("qm-{}", &hex[..16])
}

fn load_identity_from_dir(dir: &Path) -> Result<DeviceIdentity, MvpError> {
    let meta_raw = fs::read_to_string(dir.join(IDENTITY_META_FILE))
        .map_err(|err| MvpError::Storage(format!("failed to read identity metadata: {err}")))?;
    let cert_der = fs::read(dir.join(IDENTITY_CERT_FILE))
        .map_err(|err| MvpError::Storage(format!("failed to read identity certificate: {err}")))?;
    let key_der = fs::read(dir.join(IDENTITY_KEY_FILE))
        .map_err(|err| MvpError::Storage(format!("failed to read identity private key: {err}")))?;

    if cert_der.is_empty() || key_der.is_empty() {
        return Err(MvpError::Identity(
            "stored identity certificate or key file is empty".to_string(),
        ));
    }

    let root = parse_json(&meta_raw)
        .map_err(|err| MvpError::Storage(format!("invalid identity metadata JSON: {err}")))?;

    let device_id = root
        .get("device_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| MvpError::Storage("identity metadata missing `device_id`".to_string()))?
        .to_string();

    let device_name = root
        .get("device_name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| MvpError::Storage("identity metadata missing `device_name`".to_string()))?
        .to_string();

    let expected_fp_str = root
        .get("fingerprint")
        .and_then(|v| v.as_str())
        .ok_or_else(|| MvpError::Storage("identity metadata missing `fingerprint`".to_string()))?;
    let expected_fp = DeviceFingerprint::parse_hex(expected_fp_str)?;
    let actual_fp = DeviceFingerprint::from_der(&cert_der);

    if actual_fp != expected_fp {
        return Err(MvpError::Identity(format!(
            "stored certificate fingerprint mismatch: metadata expects {expected_fp}, certificate has {actual_fp}"
        )));
    }

    Ok(DeviceIdentity {
        device_id,
        device_name,
        cert_der,
        key_der,
        fingerprint: actual_fp,
        persistent: true,
    })
}

fn save_identity_to_dir(dir: &Path, identity: &DeviceIdentity) -> Result<(), MvpError> {
    ensure_dir_secure(dir)?;

    let mut meta_json = String::new();
    meta_json.push_str("{\n");
    let _ = writeln!(
        meta_json,
        "  \"schema_version\": {IDENTITY_SCHEMA_VERSION},"
    );
    let _ = writeln!(
        meta_json,
        "  \"device_id\": {},",
        json_escape(&identity.device_id)
    );
    let _ = writeln!(
        meta_json,
        "  \"device_name\": {},",
        json_escape(&identity.device_name)
    );
    let _ = writeln!(
        meta_json,
        "  \"fingerprint\": {}",
        json_escape(&identity.fingerprint.to_hex_colon())
    );
    meta_json.push_str("}\n");

    write_file_atomic_secure(&dir.join(IDENTITY_CERT_FILE), &identity.cert_der)?;
    write_file_atomic_secure(&dir.join(IDENTITY_KEY_FILE), &identity.key_der)?;
    write_file_atomic_secure(&dir.join(IDENTITY_META_FILE), meta_json.as_bytes())?;
    Ok(())
}

/// Ensures `dir` exists and sets Unix directory permissions to `0700`.
pub(crate) fn ensure_dir_secure(dir: &Path) -> Result<(), MvpError> {
    fs::create_dir_all(dir)
        .map_err(|err| MvpError::Storage(format!("failed to create directory: {err}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|err| {
            MvpError::Storage(format!("failed to set directory mode 0700: {err}"))
        })?;
    }
    Ok(())
}

/// Atomically writes `bytes` to `target` using a sibling temporary file with Unix mode `0600`.
pub(crate) fn write_file_atomic_secure(target: &Path, bytes: &[u8]) -> Result<(), MvpError> {
    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    let parent = target
        .parent()
        .ok_or_else(|| MvpError::Storage("target file path has no parent directory".to_string()))?;
    ensure_dir_secure(parent)?;

    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("quickmote-file");
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

    let write_res = (|| -> Result<(), MvpError> {
        let mut file = create_secure_temp_file(&tmp_path)?;
        file.write_all(bytes)
            .map_err(|err| MvpError::Storage(format!("failed writing temporary file: {err}")))?;
        file.sync_all()
            .map_err(|err| MvpError::Storage(format!("failed syncing temporary file: {err}")))?;
        drop(file);
        fs::rename(&tmp_path, target).map_err(|err| {
            MvpError::Storage(format!("failed renaming temporary file into place: {err}"))
        })?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

fn create_secure_temp_file(path: &Path) -> Result<fs::File, MvpError> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts
        .open(path)
        .map_err(|err| MvpError::Storage(format!("failed creating temporary file: {err}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|err| MvpError::Storage(format!("failed setting file mode 0600: {err}")))?;
    }
    Ok(file)
}

/// Escapes an arbitrary string as an RFC 8259 JSON string literal without redaction.
pub(crate) fn json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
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

#[cfg(unix)]
mod advisory_lock {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::path::{Path, PathBuf};

    use crate::error::MvpError;
    use crate::identity::ensure_dir_secure;

    const LOCK_SH: i32 = 1;
    const LOCK_EX: i32 = 2;
    const LOCK_UN: i32 = 8;

    extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }

    /// Cross-process advisory lock backed by a `.lock` sidecar file and Unix `flock(2)`.
    pub(crate) struct FileLockGuard {
        file: File,
    }

    impl FileLockGuard {
        pub(crate) fn acquire_exclusive(target: &Path) -> Result<Self, MvpError> {
            Self::acquire(target, LOCK_EX)
        }

        pub(crate) fn acquire_shared(target: &Path) -> Result<Self, MvpError> {
            Self::acquire(target, LOCK_SH)
        }

        fn acquire(target: &Path, operation: i32) -> Result<Self, MvpError> {
            let parent = target.parent().ok_or_else(|| {
                MvpError::Storage("lock target path has no parent directory".to_string())
            })?;
            ensure_dir_secure(parent)?;

            let mut lock_os = target.as_os_str().to_os_string();
            lock_os.push(".lock");
            let lock_path = PathBuf::from(lock_os);

            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(&lock_path)
                .map_err(|err| MvpError::Storage(format!("failed to open lock file: {err}")))?;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(|err| {
                    MvpError::Storage(format!("failed setting lock file mode 0600: {err}"))
                })?;

            let fd = file.as_raw_fd();
            loop {
                // SAFETY: `fd` is a valid open file descriptor owned by `file` and `operation`
                // is either `LOCK_SH` or `LOCK_EX`.
                let rc = unsafe { flock(fd, operation) };
                if rc == 0 {
                    return Ok(Self { file });
                }
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(MvpError::Storage(format!(
                    "failed to acquire advisory file lock: {err}"
                )));
            }
        }
    }

    impl Drop for FileLockGuard {
        fn drop(&mut self) {
            let fd = self.file.as_raw_fd();
            // SAFETY: `fd` is a valid open file descriptor owned by `self.file`.
            let _ = unsafe { flock(fd, LOCK_UN) };
        }
    }
}

#[cfg(not(unix))]
mod advisory_lock {
    use std::path::Path;

    use crate::error::MvpError;

    /// Safe no-op advisory lock fallback on non-Unix platforms.
    pub(crate) struct FileLockGuard;

    impl FileLockGuard {
        pub(crate) fn acquire_exclusive(_target: &Path) -> Result<Self, MvpError> {
            Ok(Self)
        }

        pub(crate) fn acquire_shared(_target: &Path) -> Result<Self, MvpError> {
            Ok(Self)
        }
    }
}

pub(crate) use advisory_lock::FileLockGuard;
