//! One-time pairing codes (5-minute TTL), QR payload framing, and confirmation codes.

use std::collections::HashMap;
use std::fmt::{self, Write as _};
use std::io::Read;

use sha2::{Digest, Sha256};

use crate::error::MvpError;
use crate::identity::DeviceFingerprint;

/// Default lifetime of a single-use pairing code in seconds (5 minutes).
pub const DEFAULT_PAIRING_TTL_SECS: u64 = 300;

/// Unambiguous uppercase base32-like alphabet (excludes `0`, `1`, `I`, `L`, `O`, `U`).
const CODE_ALPHABET: &[u8; 30] = b"23456789ABCDEFGHJKMNPQRSTVWXYZ";
const QR_SCHEME_PREFIX: &str = "quickmote://pair?";

/// Normalized single-use pairing code formatted as `XXXX-XXXX` (or `XXX-XXX`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PairingCode(String);

impl PairingCode {
    /// Parses and normalizes a user-entered pairing code.
    ///
    /// Whitespace and hyphens are ignored, letters are uppercased, and characters outside the
    /// unambiguous pairing alphabet (`23456789ABCDEFGHJKMNPQRSTVWXYZ`) are rejected. Both 8-char
    /// (`XXXX-XXXX`) and 6-char (`XXX-XXX`) codes are accepted.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Pairing`] if the code has an unsupported length or invalid characters.
    pub fn parse(raw: &str) -> Result<Self, MvpError> {
        let mut clean = String::with_capacity(8);
        for ch in raw.chars() {
            if ch.is_ascii_whitespace() || ch == '-' {
                continue;
            }
            let upper = ch.to_ascii_uppercase();
            if !upper.is_ascii() || !CODE_ALPHABET.contains(&(upper as u8)) {
                return Err(MvpError::Pairing(format!(
                    "pairing code contains invalid or ambiguous character `{ch}`"
                )));
            }
            clean.push(upper);
        }

        let formatted = match clean.len() {
            8 => format!("{}-{}", &clean[..4], &clean[4..]),
            6 => format!("{}-{}", &clean[..3], &clean[3..]),
            len => {
                return Err(MvpError::Pairing(format!(
                    "pairing code must contain 6 or 8 characters, got {len}"
                )));
            }
        };

        Ok(Self(formatted))
    }

    /// Returns the canonical hyphenated uppercase representation of the pairing code.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Generates a cryptographically random 8-character (`XXXX-XXXX`) pairing code from the OS CSPRNG.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Pairing`] if the OS cryptographic random source cannot be read.
    pub fn generate() -> Result<Self, MvpError> {
        let mut chars = [0u8; 8];
        let mut filled = 0usize;

        while filled < chars.len() {
            let entropy = csprng_block()?;
            // Rejection sampling: 240 is the largest multiple of 30 <= 255 (zero modulo bias).
            for byte in entropy {
                if byte < 240 {
                    chars[filled] = CODE_ALPHABET[(byte % 30) as usize];
                    filled += 1;
                    if filled == chars.len() {
                        break;
                    }
                }
            }
        }

        let left = std::str::from_utf8(&chars[..4]).map_err(|err| {
            MvpError::Pairing(format!(
                "generated pairing code prefix was not UTF-8: {err}"
            ))
        })?;
        let right = std::str::from_utf8(&chars[4..]).map_err(|err| {
            MvpError::Pairing(format!(
                "generated pairing code suffix was not UTF-8: {err}"
            ))
        })?;
        Ok(Self(format!("{left}-{right}")))
    }
}

impl fmt::Display for PairingCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Active or consumed single-use pairing challenge issued by a Quickmote host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingChallenge {
    /// Single-use human-enterable pairing code.
    pub code: PairingCode,
    /// Stable device identifier of the issuing host.
    pub host_device_id: String,
    /// Human-readable display name of the issuing host.
    pub host_name: String,
    /// SHA-256 certificate fingerprint of the issuing host.
    pub host_fingerprint: DeviceFingerprint,
    /// Reachable Tailscale address (`ip:port` or `host:port`) of the host.
    pub host_addr: String,
    /// Creation timestamp in seconds since Unix epoch (or monotonic test clock).
    pub created_at_secs: u64,
    /// Expiration timestamp in seconds (`now_secs >= expires_at_secs` is expired).
    pub expires_at_secs: u64,
    /// A desktop invitation must be released by the host before redemption.
    pub approval_required: bool,
    /// Whether this challenge has already been redeemed.
    pub consumed: bool,
}

impl PairingChallenge {
    /// Returns `true` when `now_secs` has reached or passed `expires_at_secs`.
    #[must_use]
    pub const fn is_expired(&self, now_secs: u64) -> bool {
        now_secs >= self.expires_at_secs
    }

    /// Returns `true` when this challenge has not expired, has not been consumed, and does not
    /// await host approval.
    #[must_use]
    pub const fn is_redeemable(&self, now_secs: u64) -> bool {
        !self.consumed && !self.approval_required && !self.is_expired(now_secs)
    }
}

/// Manages issuance, single-use redemption, and expiration of host pairing challenges.
#[derive(Debug, Default)]
pub struct PairingManager {
    challenges: HashMap<PairingCode, PairingChallenge>,
}

impl PairingManager {
    /// Creates an empty [`PairingManager`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Issues a new cryptographically random single-use [`PairingChallenge`] that is immediately
    /// redeemable without separate host approval.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Pairing`] if OS CSPRNG entropy cannot be obtained.
    pub fn issue_code(
        &mut self,
        host_device_id: impl Into<String>,
        host_name: impl Into<String>,
        host_fingerprint: DeviceFingerprint,
        host_addr: impl Into<String>,
        now_secs: u64,
        ttl_secs: u64,
    ) -> Result<PairingChallenge, MvpError> {
        self.issue_code_with_approval(
            host_device_id,
            host_name,
            host_fingerprint,
            host_addr,
            now_secs,
            ttl_secs,
            false,
        )
    }

    /// Issues a new cryptographically random single-use [`PairingChallenge`] with configurable
    /// host approval gating.
    ///
    /// When `approval_required` is `true`, [`Self::redeem_code`] refuses the challenge until the
    /// host explicitly releases it via [`Self::approve_code`].
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Pairing`] if OS CSPRNG entropy cannot be obtained.
    #[allow(clippy::too_many_arguments)]
    pub fn issue_code_with_approval(
        &mut self,
        host_device_id: impl Into<String>,
        host_name: impl Into<String>,
        host_fingerprint: DeviceFingerprint,
        host_addr: impl Into<String>,
        now_secs: u64,
        ttl_secs: u64,
        approval_required: bool,
    ) -> Result<PairingChallenge, MvpError> {
        let mut code = PairingCode::generate()?;
        while self.challenges.contains_key(&code) {
            code = PairingCode::generate()?;
        }

        let challenge = PairingChallenge {
            code: code.clone(),
            host_device_id: host_device_id.into(),
            host_name: host_name.into(),
            host_fingerprint,
            host_addr: host_addr.into(),
            created_at_secs: now_secs,
            expires_at_secs: now_secs.saturating_add(ttl_secs),
            approval_required,
            consumed: false,
        };
        self.challenges.insert(code, challenge.clone());
        Ok(challenge)
    }

    /// Releases a pending approval-gated pairing challenge so it can be redeemed once.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Pairing`] if `code` is malformed, unknown, already consumed, expired,
    /// or not awaiting approval.
    pub fn approve_code(
        &mut self,
        code: &str,
        now_secs: u64,
    ) -> Result<&PairingChallenge, MvpError> {
        let normalized = PairingCode::parse(code)?;
        let challenge = self
            .challenges
            .get_mut(&normalized)
            .ok_or_else(|| MvpError::Pairing("unknown pairing code".to_string()))?;

        if challenge.consumed {
            return Err(MvpError::Pairing(
                "pairing code has already been used".to_string(),
            ));
        }
        if challenge.is_expired(now_secs) {
            return Err(MvpError::Pairing("pairing code has expired".to_string()));
        }
        if !challenge.approval_required {
            return Err(MvpError::Pairing(
                "pairing code does not require approval or is already approved".to_string(),
            ));
        }

        challenge.approval_required = false;
        Ok(challenge)
    }

    /// Redeems a single-use pairing code at `now_secs`.
    ///
    /// On success, marks the challenge as consumed so any subsequent attempt fails.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::Pairing`] if `code` is malformed, unknown, already consumed, expired,
    /// or still awaiting host approval.
    pub fn redeem_code(
        &mut self,
        code: &str,
        now_secs: u64,
    ) -> Result<&PairingChallenge, MvpError> {
        let normalized = PairingCode::parse(code)?;
        let challenge = self
            .challenges
            .get_mut(&normalized)
            .ok_or_else(|| MvpError::Pairing("unknown pairing code".to_string()))?;

        if challenge.consumed {
            return Err(MvpError::Pairing(
                "pairing code has already been used".to_string(),
            ));
        }
        if challenge.is_expired(now_secs) {
            return Err(MvpError::Pairing("pairing code has expired".to_string()));
        }
        if challenge.approval_required {
            return Err(MvpError::Pairing(
                "pairing code requires host approval before redemption".to_string(),
            ));
        }

        challenge.consumed = true;
        Ok(challenge)
    }

    /// Removes all challenges whose expiration timestamp has been reached at `now_secs`.
    ///
    /// Returns the number of pruned challenges.
    pub fn prune_expired(&mut self, now_secs: u64) -> usize {
        let before = self.challenges.len();
        self.challenges
            .retain(|_, challenge| !challenge.is_expired(now_secs));
        before - self.challenges.len()
    }
}

/// Decoded QR pairing URI payload (`quickmote://pair?...`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrPairingPayload {
    /// Host device identifier.
    pub host_device_id: String,
    /// Optional human-readable host name.
    pub host_name: Option<String>,
    /// Host certificate SHA-256 fingerprint.
    pub host_fingerprint: DeviceFingerprint,
    /// Single-use pairing code.
    pub code: PairingCode,
    /// Host address (`ip:port` or hostname).
    pub host_addr: String,
}

/// Formats a [`PairingChallenge`] as a `quickmote://pair?...` URI suitable for QR encoding.
#[must_use]
pub fn format_qr_payload(challenge: &PairingChallenge) -> String {
    let mut uri = String::from(QR_SCHEME_PREFIX);
    let _ = write!(
        uri,
        "host={}&fp={}&code={}&addr={}",
        percent_encode(&challenge.host_device_id),
        challenge.host_fingerprint.to_hex_plain(),
        percent_encode(challenge.code.as_str()),
        percent_encode(&challenge.host_addr),
    );
    if !challenge.host_name.trim().is_empty() {
        let _ = write!(uri, "&name={}", percent_encode(&challenge.host_name));
    }
    uri
}

/// Parses a `quickmote://pair?...` QR pairing payload URI.
///
/// # Errors
///
/// Returns [`MvpError::Pairing`] if the URI scheme is wrong, required fields (`host`, `fp`,
/// `code`, `addr`) are missing or empty, percent-encoding is malformed, or the fingerprint/code is
/// invalid.
pub fn parse_qr_payload(uri: &str) -> Result<QrPairingPayload, MvpError> {
    let trimmed = uri.trim();
    let Some(query) = trimmed.strip_prefix(QR_SCHEME_PREFIX) else {
        return Err(MvpError::Pairing(
            "QR payload must begin with `quickmote://pair?`".to_string(),
        ));
    };

    let mut host_device_id: Option<String> = None;
    let mut host_name: Option<String> = None;
    let mut host_fingerprint: Option<DeviceFingerprint> = None;
    let mut code: Option<PairingCode> = None;
    let mut host_addr: Option<String> = None;

    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let Some((key, raw_value)) = pair.split_once('=') else {
            return Err(MvpError::Pairing(format!(
                "malformed query pair `{pair}` in QR payload"
            )));
        };
        let value = percent_decode(raw_value)?;
        match key {
            "host" => host_device_id = Some(value),
            "name" => {
                if !value.trim().is_empty() {
                    host_name = Some(value);
                }
            }
            "fp" => {
                let fp = DeviceFingerprint::parse_hex(&value)
                    .map_err(|err| MvpError::Pairing(format!("invalid QR fingerprint: {err}")))?;
                host_fingerprint = Some(fp);
            }
            "code" => {
                code = Some(PairingCode::parse(&value)?);
            }
            "addr" => host_addr = Some(value),
            _ => {}
        }
    }

    let host_device_id = host_device_id
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| MvpError::Pairing("QR payload missing `host` parameter".to_string()))?;
    let host_fingerprint = host_fingerprint
        .ok_or_else(|| MvpError::Pairing("QR payload missing `fp` parameter".to_string()))?;
    let code =
        code.ok_or_else(|| MvpError::Pairing("QR payload missing `code` parameter".to_string()))?;
    let host_addr = host_addr
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| MvpError::Pairing("QR payload missing `addr` parameter".to_string()))?;

    Ok(QrPairingPayload {
        host_device_id,
        host_name,
        host_fingerprint,
        code,
        host_addr,
    })
}

/// Derives a deterministic symmetric 6-digit confirmation code for interactive first-connection
/// verification on both client and host.
///
/// The fingerprints are sorted lexicographically prior to hashing so both sides compute the exact
/// same 6-digit code regardless of argument order.
#[must_use]
pub fn derive_confirmation_code(
    client_fp: &DeviceFingerprint,
    host_fp: &DeviceFingerprint,
) -> String {
    let (first, second) = if client_fp.as_bytes() <= host_fp.as_bytes() {
        (client_fp.as_bytes(), host_fp.as_bytes())
    } else {
        (host_fp.as_bytes(), client_fp.as_bytes())
    };

    let mut hasher = Sha256::new();
    hasher.update(b"quickmote-pair-confirm-v1");
    hasher.update(first);
    hasher.update(second);
    let digest = hasher.finalize();

    let raw = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
    let six_digits = raw % 1_000_000;
    format!("{six_digits:06}")
}

fn csprng_block() -> Result<[u8; 32], MvpError> {
    #[cfg(unix)]
    {
        let mut file = std::fs::File::open("/dev/urandom").map_err(|err| {
            MvpError::Pairing(format!("failed to open OS CSPRNG /dev/urandom: {err}"))
        })?;
        let mut out = [0u8; 32];
        file.read_exact(&mut out).map_err(|err| {
            MvpError::Pairing(format!("failed to read OS CSPRNG /dev/urandom: {err}"))
        })?;
        Ok(out)
    }

    #[cfg(not(unix))]
    {
        let key_pair = rcgen::KeyPair::generate().map_err(|err| {
            MvpError::Pairing(format!("failed to obtain cryptographic entropy: {err}"))
        })?;
        let digest = Sha256::digest(key_pair.serialize_der());
        let mut out = [0u8; 32];
        out.copy_from_slice(&digest);
        Ok(out)
    }
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn percent_decode(input: &str) -> Result<String, MvpError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'%' {
            if idx + 2 >= bytes.len() {
                return Err(MvpError::Pairing(
                    "truncated percent-encoding in QR payload".to_string(),
                ));
            }
            let hex = std::str::from_utf8(&bytes[idx + 1..idx + 3]).map_err(|_| {
                MvpError::Pairing("non-ASCII percent-encoding in QR payload".to_string())
            })?;
            let decoded = u8::from_str_radix(hex, 16).map_err(|_| {
                MvpError::Pairing(format!("invalid percent-encoding `%{hex}` in QR payload"))
            })?;
            out.push(decoded);
            idx += 3;
        } else {
            out.push(bytes[idx]);
            idx += 1;
        }
    }
    String::from_utf8(out)
        .map_err(|_| MvpError::Pairing("QR payload parameter is not valid UTF-8".to_string()))
}
