//! Persistent storage for `xdg-desktop-portal` ScreenCast `restore_token` values.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::frame::CaptureError;

/// A persisted portal `restore_token` entry associated with a capture profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreTokenRecord {
    /// Logical capture profile name (e.g., `"default"` or `"workstation"`).
    pub profile: String,
    /// Opaque portal `restore_token` string returned by `ScreenCast.Start`.
    pub token: String,
    /// Unix epoch timestamp in seconds when the token was last saved.
    pub updated_epoch_secs: u64,
}

/// Storage seam for loading, saving, and clearing portal restore tokens.
pub trait RestoreTokenStore {
    /// Loads the stored restore token for `profile`, or `Ok(None)` if absent.
    fn load(&self, profile: &str) -> Result<Option<String>, CaptureError>;

    /// Saves (or atomically overwrites) the restore token for `profile`.
    fn save(&mut self, profile: &str, token: &str) -> Result<(), CaptureError>;

    /// Removes any stored restore token for `profile` (idempotent if absent).
    fn clear(&mut self, profile: &str) -> Result<(), CaptureError>;
}

/// Validates a capture profile identifier against empty values and path traversal.
pub(crate) fn validate_profile(profile: &str) -> Result<(), CaptureError> {
    if profile.is_empty() {
        return Err(CaptureError::InvalidConfig(
            "restore token profile name must not be empty".into(),
        ));
    }
    if profile.starts_with('.') || profile.contains("..") {
        return Err(CaptureError::InvalidConfig(format!(
            "restore token profile '{profile}' contains disallowed dot segments"
        )));
    }
    if !profile
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(CaptureError::InvalidConfig(format!(
            "restore token profile '{profile}' contains invalid characters"
        )));
    }
    Ok(())
}

fn validate_token(token: &str) -> Result<(), CaptureError> {
    if token.trim().is_empty() {
        return Err(CaptureError::InvalidConfig(
            "restore token must not be empty or whitespace".into(),
        ));
    }
    if token
        .bytes()
        .any(|b| b == b'\n' || b == b'\r' || b == b'\0')
    {
        return Err(CaptureError::InvalidConfig(
            "restore token must not contain newlines or NUL bytes".into(),
        ));
    }
    Ok(())
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Deterministic in-memory [`RestoreTokenStore`] for unit and integration tests.
#[derive(Debug, Default, Clone)]
pub struct InMemoryTokenStore {
    records: BTreeMap<String, RestoreTokenRecord>,
}

impl InMemoryTokenStore {
    /// Creates an empty in-memory token store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads the full [`RestoreTokenRecord`] (including timestamp) for `profile`.
    pub fn load_record(&self, profile: &str) -> Result<Option<RestoreTokenRecord>, CaptureError> {
        validate_profile(profile)?;
        Ok(self.records.get(profile).cloned())
    }
}

impl RestoreTokenStore for InMemoryTokenStore {
    fn load(&self, profile: &str) -> Result<Option<String>, CaptureError> {
        Ok(self.load_record(profile)?.map(|rec| rec.token))
    }

    fn save(&mut self, profile: &str, token: &str) -> Result<(), CaptureError> {
        validate_profile(profile)?;
        validate_token(token)?;
        let record = RestoreTokenRecord {
            profile: profile.to_owned(),
            token: token.to_owned(),
            updated_epoch_secs: now_epoch_secs(),
        };
        self.records.insert(profile.to_owned(), record);
        Ok(())
    }

    fn clear(&mut self, profile: &str) -> Result<(), CaptureError> {
        validate_profile(profile)?;
        self.records.remove(profile);
        Ok(())
    }
}

/// Atomic filesystem-backed [`RestoreTokenStore`] enforcing Unix `0o600` permissions.
#[derive(Debug, Clone)]
pub struct FileTokenStore {
    root_dir: PathBuf,
}

impl FileTokenStore {
    /// Creates a file-backed token store storing `<profile>.token` files under `root_dir`.
    pub fn new(root_dir: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: root_dir.into(),
        }
    }

    /// Returns the directory where token files are stored.
    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    fn token_path(&self, profile: &str) -> Result<PathBuf, CaptureError> {
        validate_profile(profile)?;
        Ok(self.root_dir.join(format!("{profile}.token")))
    }

    /// Loads the full persisted [`RestoreTokenRecord`] for `profile`, or `Ok(None)` if absent.
    pub fn load_record(&self, profile: &str) -> Result<Option<RestoreTokenRecord>, CaptureError> {
        let path = self.token_path(profile)?;
        let content = match fs::read_to_string(&path) {
            Ok(c) => c,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                return Err(CaptureError::Io(format!(
                    "failed to read restore token file: {err}"
                )));
            }
        };
        parse_record(&content, profile).map(Some)
    }
}

impl RestoreTokenStore for FileTokenStore {
    fn load(&self, profile: &str) -> Result<Option<String>, CaptureError> {
        Ok(self.load_record(profile)?.map(|rec| rec.token))
    }

    fn save(&mut self, profile: &str, token: &str) -> Result<(), CaptureError> {
        let final_path = self.token_path(profile)?;
        validate_token(token)?;

        fs::create_dir_all(&self.root_dir).map_err(|err| {
            CaptureError::Io(format!("failed to create token store directory: {err}"))
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.root_dir, fs::Permissions::from_mode(0o700)).map_err(
                |err| {
                    CaptureError::Io(format!(
                        "failed to set 0700 permissions on token store directory: {err}"
                    ))
                },
            )?;
        }

        let record = RestoreTokenRecord {
            profile: profile.to_owned(),
            token: token.to_owned(),
            updated_epoch_secs: now_epoch_secs(),
        };
        let serialized = serialize_record(&record);

        static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = self
            .root_dir
            .join(format!(".tmp-{profile}-{}-{seq}", std::process::id()));

        let write_result = write_private_temp_file(&tmp_path, serialized.as_bytes());
        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        if let Err(err) = fs::rename(&tmp_path, &final_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(CaptureError::Io(format!(
                "failed to atomically replace restore token file: {err}"
            )));
        }

        Ok(())
    }

    fn clear(&mut self, profile: &str) -> Result<(), CaptureError> {
        let path = self.token_path(profile)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(err) => Err(CaptureError::Io(format!(
                "failed to remove restore token file: {err}"
            ))),
        }
    }
}

fn write_private_temp_file(path: &Path, bytes: &[u8]) -> Result<(), CaptureError> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    let mut file = opts
        .open(path)
        .map_err(|err| CaptureError::Io(format!("failed to create temp token file: {err}")))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o600);
        file.set_permissions(perms)
            .map_err(|err| CaptureError::Io(format!("failed to set 0600 permissions: {err}")))?;
    }

    file.write_all(bytes)
        .map_err(|err| CaptureError::Io(format!("failed to write temp token file: {err}")))?;
    file.sync_all()
        .map_err(|err| CaptureError::Io(format!("failed to sync temp token file: {err}")))?;
    Ok(())
}

fn serialize_record(record: &RestoreTokenRecord) -> String {
    format!(
        "profile={}\ntoken={}\nupdated_epoch_secs={}\n",
        record.profile, record.token, record.updated_epoch_secs
    )
}

fn parse_record(content: &str, expected_profile: &str) -> Result<RestoreTokenRecord, CaptureError> {
    let mut profile: Option<String> = None;
    let mut token: Option<String> = None;
    let mut updated_epoch_secs: Option<u64> = None;

    for line in content.lines() {
        if let Some(val) = line.strip_prefix("profile=") {
            profile = Some(val.to_owned());
        } else if let Some(val) = line.strip_prefix("token=") {
            token = Some(val.to_owned());
        } else if let Some(val) = line.strip_prefix("updated_epoch_secs=") {
            updated_epoch_secs = val.parse::<u64>().ok();
        }
    }

    let parsed_profile = profile.ok_or_else(|| {
        CaptureError::Io("corrupt restore token file: missing profile field".into())
    })?;
    if parsed_profile != expected_profile {
        return Err(CaptureError::Io(
            "corrupt restore token file: profile mismatch".into(),
        ));
    }
    let parsed_token = token.ok_or_else(|| {
        CaptureError::Io("corrupt restore token file: missing token field".into())
    })?;
    validate_token(&parsed_token)?;
    let parsed_ts = updated_epoch_secs.ok_or_else(|| {
        CaptureError::Io("corrupt restore token file: missing or invalid timestamp".into())
    })?;

    Ok(RestoreTokenRecord {
        profile: parsed_profile,
        token: parsed_token,
        updated_epoch_secs: parsed_ts,
    })
}
