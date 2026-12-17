//! Ephemeral self-signed TLS 1.3 identities, SHA-256 certificate fingerprints, and Quinn crypto configs.

use std::fmt;
use std::sync::Arc;

use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, Error as RustlsError, SignatureScheme};
use sha2::{Digest, Sha256};

use crate::error::TransportError;

/// Application-Layer Protocol Negotiation (ALPN) identifier for Quickmote QUIC v1 sessions.
pub const QUICKMOTE_ALPN: &[u8] = b"quickmote/1";

/// SHA-256 fingerprint of a DER-encoded X.509 leaf certificate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CertificateFingerprint([u8; 32]);

impl CertificateFingerprint {
    /// Computes the SHA-256 fingerprint of a DER-encoded certificate.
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
            use std::fmt::Write as _;
            let _ = write!(out, "{byte:02x}");
        }
        out
    }

    /// Parses a SHA-256 fingerprint from either colon-separated (`aa:bb:...`) or plain 64-character
    /// hexadecimal text (case-insensitive).
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::InvalidFingerprint`] if the string has the wrong length, malformed
    /// colon delimiters, or non-hexadecimal characters.
    pub fn parse_hex(s: &str) -> Result<Self, TransportError> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err(TransportError::InvalidFingerprint(
                "fingerprint string must not be empty".to_string(),
            ));
        }

        let mut bytes = [0u8; 32];
        if trimmed.contains(':') {
            let parts: Vec<&str> = trimmed.split(':').collect();
            if parts.len() != 32 {
                return Err(TransportError::InvalidFingerprint(format!(
                    "expected 32 colon-separated hex octets, got {}",
                    parts.len()
                )));
            }
            for (idx, part) in parts.iter().enumerate() {
                if part.len() != 2 {
                    return Err(TransportError::InvalidFingerprint(format!(
                        "octet {idx} must be exactly 2 hex characters, got `{part}`"
                    )));
                }
                bytes[idx] = u8::from_str_radix(part, 16).map_err(|_| {
                    TransportError::InvalidFingerprint(format!(
                        "octet {idx} contains invalid hex `{part}`"
                    ))
                })?;
            }
        } else {
            if trimmed.len() != 64 {
                return Err(TransportError::InvalidFingerprint(format!(
                    "expected 64 plain hex characters, got {}",
                    trimmed.len()
                )));
            }
            let (pairs, _) = trimmed.as_bytes().as_chunks::<2>();
            for (idx, chunk) in pairs.iter().enumerate() {
                let hex_pair = std::str::from_utf8(chunk).map_err(|_| {
                    TransportError::InvalidFingerprint(
                        "fingerprint contains non-ASCII bytes".to_string(),
                    )
                })?;
                bytes[idx] = u8::from_str_radix(hex_pair, 16).map_err(|_| {
                    TransportError::InvalidFingerprint(format!(
                        "byte {idx} contains invalid hex `{hex_pair}`"
                    ))
                })?;
            }
        }

        Ok(Self(bytes))
    }
}

impl fmt::Display for CertificateFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex_colon())
    }
}

/// Ephemeral in-memory self-signed X.509 certificate and PKCS#8 private key (DER bytes only).
#[derive(Clone)]
pub struct EphemeralIdentity {
    cert_der: Vec<u8>,
    key_der: Vec<u8>,
    fingerprint: CertificateFingerprint,
}

impl fmt::Debug for EphemeralIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EphemeralIdentity")
            .field("fingerprint", &self.fingerprint)
            .field("cert_der_len", &self.cert_der.len())
            .finish_non_exhaustive()
    }
}

impl EphemeralIdentity {
    /// Generates a fresh ephemeral self-signed certificate and private key in memory for
    /// `subject_alt_name`.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Tls`] when `subject_alt_name` is blank or certificate generation
    /// fails.
    pub fn generate(subject_alt_name: &str) -> Result<Self, TransportError> {
        let san = subject_alt_name.trim();
        if san.is_empty() {
            return Err(TransportError::Tls(
                "subject_alt_name must not be empty".to_string(),
            ));
        }

        let certified_key =
            rcgen::generate_simple_self_signed(vec![san.to_string()]).map_err(|err| {
                TransportError::Tls(format!("failed to generate ephemeral cert: {err}"))
            })?;

        let cert_der = certified_key.cert.der().to_vec();
        let key_der = certified_key.key_pair.serialize_der();
        let fingerprint = CertificateFingerprint::from_der(&cert_der);

        Ok(Self {
            cert_der,
            key_der,
            fingerprint,
        })
    }

    /// Reconstructs an [`EphemeralIdentity`] from persisted DER-encoded leaf certificate and
    /// PKCS#8 private key bytes, validating that both buffers are non-empty and computing the
    /// certificate's SHA-256 fingerprint.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Tls`] when `cert_der` or `key_der` is empty.
    pub fn from_der(cert_der: Vec<u8>, key_der: Vec<u8>) -> Result<Self, TransportError> {
        if cert_der.is_empty() {
            return Err(TransportError::Tls(
                "certificate DER bytes must not be empty".to_string(),
            ));
        }
        if key_der.is_empty() {
            return Err(TransportError::Tls(
                "private key DER bytes must not be empty".to_string(),
            ));
        }
        let fingerprint = CertificateFingerprint::from_der(&cert_der);
        Ok(Self {
            cert_der,
            key_der,
            fingerprint,
        })
    }

    /// Returns the DER-encoded X.509 leaf certificate bytes.
    #[must_use]
    pub fn cert_der(&self) -> &[u8] {
        &self.cert_der
    }

    /// Returns the DER-encoded PKCS#8 private key bytes.
    #[must_use]
    pub fn key_der(&self) -> &[u8] {
        &self.key_der
    }

    /// Returns the SHA-256 fingerprint of this identity's leaf certificate.
    #[must_use]
    pub const fn fingerprint(&self) -> CertificateFingerprint {
        self.fingerprint
    }
}

/// Client certificate authentication policy enforced by Quickmote QUIC servers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ClientAuthPolicy {
    /// Do not request or verify a client certificate (default for backwards compatibility).
    #[default]
    Disabled,
    /// Request an optional client certificate and accept any validly signed certificate so the
    /// host can inspect the peer's SHA-256 fingerprint at the session authorization layer.
    AcceptAnyClientCert,
    /// Mutual TLS 1.3 requiring the client to present a leaf certificate whose SHA-256
    /// fingerprint appears in the allowlist and passes TLS 1.3 signature verification.
    PinnedClientAllowList(Vec<CertificateFingerprint>),
}

/// Server certificate verification policy used by Quickmote QUIC clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustPolicy {
    /// Require the server's leaf DER certificate SHA-256 fingerprint to match exactly while still
    /// verifying TLS 1.3 handshake signatures.
    PinnedFingerprint(CertificateFingerprint),
    /// Prototype trust-on-first-use policy accepting ephemeral self-signed certificates while still
    /// verifying TLS 1.3 handshake signatures.
    PrototypeTrustOnFirstUse,
}

// -- rustls 0.23.49 deprecated ring::default_provider in favor of aws-lc-rs, while this crate pins the ring feature.
#[allow(deprecated)]
fn ring_crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Builds a TLS 1.3 [`QuicServerConfig`] for `identity` configured with [`QUICKMOTE_ALPN`],
/// [`ClientAuthPolicy::Disabled`], and the explicit `ring` crypto provider.
///
/// # Errors
///
/// Returns [`TransportError::Tls`] if the certificate, private key, or QUIC TLS configuration is
/// invalid.
pub fn build_server_crypto_config(
    identity: &EphemeralIdentity,
) -> Result<QuicServerConfig, TransportError> {
    build_server_crypto_config_with_client_auth(identity, ClientAuthPolicy::Disabled)
}

/// Builds a TLS 1.3 [`QuicServerConfig`] for `identity` enforcing `client_auth`, configured with
/// [`QUICKMOTE_ALPN`] and the explicit `ring` crypto provider.
///
/// # Errors
///
/// Returns [`TransportError::Tls`] if the certificate, private key, or QUIC TLS configuration is
/// invalid.
pub fn build_server_crypto_config_with_client_auth(
    identity: &EphemeralIdentity,
    client_auth: ClientAuthPolicy,
) -> Result<QuicServerConfig, TransportError> {
    let provider = ring_crypto_provider();
    let cert_chain = vec![CertificateDer::from(identity.cert_der.clone())];
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key_der.clone()));
    let algorithms = provider.signature_verification_algorithms;

    let builder = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|err| {
            TransportError::Tls(format!("TLS 1.3 server version setup failed: {err}"))
        })?;

    let mut server_config = match client_auth {
        ClientAuthPolicy::Disabled => builder
            .with_no_client_auth()
            .with_single_cert(cert_chain, key_der)
            .map_err(|err| {
                TransportError::Tls(format!("failed to configure server cert: {err}"))
            })?,
        policy => {
            let verifier = Arc::new(QuickmoteClientCertVerifier::new(policy, algorithms));
            builder
                .with_client_cert_verifier(verifier)
                .with_single_cert(cert_chain, key_der)
                .map_err(|err| {
                    TransportError::Tls(format!("failed to configure server cert: {err}"))
                })?
        }
    };

    server_config.alpn_protocols = vec![QUICKMOTE_ALPN.to_vec()];

    QuicServerConfig::try_from(server_config)
        .map_err(|err| TransportError::Tls(format!("failed to build Quinn server config: {err}")))
}

/// Builds a TLS 1.3 [`QuicClientConfig`] enforcing `trust_policy`, [`QUICKMOTE_ALPN`], and the
/// explicit `ring` crypto provider without presenting a client certificate.
///
/// # Errors
///
/// Returns [`TransportError::Tls`] if the TLS or QUIC client configuration fails to initialize.
pub fn build_client_crypto_config(
    trust_policy: TrustPolicy,
) -> Result<QuicClientConfig, TransportError> {
    build_client_crypto_config_with_identity(trust_policy, None)
}

/// Builds a TLS 1.3 [`QuicClientConfig`] enforcing `trust_policy`, [`QUICKMOTE_ALPN`], the
/// explicit `ring` crypto provider, and an optional mutual-TLS `client_identity`.
///
/// # Errors
///
/// Returns [`TransportError::Tls`] if the TLS client certificate, private key, or QUIC client
/// configuration fails to initialize.
pub fn build_client_crypto_config_with_identity(
    trust_policy: TrustPolicy,
    client_identity: Option<&EphemeralIdentity>,
) -> Result<QuicClientConfig, TransportError> {
    let provider = ring_crypto_provider();
    let verifier = Arc::new(QuickmoteCertVerifier::new(
        trust_policy,
        provider.signature_verification_algorithms,
    ));

    let builder = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|err| TransportError::Tls(format!("TLS 1.3 client version setup failed: {err}")))?
        .dangerous()
        .with_custom_certificate_verifier(verifier);

    let mut client_config = match client_identity {
        Some(identity) => {
            let cert_chain = vec![CertificateDer::from(identity.cert_der.clone())];
            let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key_der.clone()));
            builder
                .with_client_auth_cert(cert_chain, key_der)
                .map_err(|err| {
                    TransportError::Tls(format!("failed to configure client auth cert: {err}"))
                })?
        }
        None => builder.with_no_client_auth(),
    };

    client_config.alpn_protocols = vec![QUICKMOTE_ALPN.to_vec()];

    QuicClientConfig::try_from(client_config)
        .map_err(|err| TransportError::Tls(format!("failed to build Quinn client config: {err}")))
}

#[derive(Debug)]
struct QuickmoteCertVerifier {
    policy: TrustPolicy,
    algorithms: WebPkiSupportedAlgorithms,
}

impl QuickmoteCertVerifier {
    const fn new(policy: TrustPolicy, algorithms: WebPkiSupportedAlgorithms) -> Self {
        Self { policy, algorithms }
    }
}

impl ServerCertVerifier for QuickmoteCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        if end_entity.as_ref().is_empty() {
            return Err(RustlsError::General(
                "server presented an empty leaf certificate".to_string(),
            ));
        }

        match self.policy {
            TrustPolicy::PinnedFingerprint(expected) => {
                let actual = CertificateFingerprint::from_der(end_entity.as_ref());
                if actual != expected {
                    return Err(RustlsError::General(format!(
                        "server certificate fingerprint mismatch: expected {expected}, got {actual}"
                    )));
                }
                Ok(ServerCertVerified::assertion())
            }
            TrustPolicy::PrototypeTrustOnFirstUse => Ok(ServerCertVerified::assertion()),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

#[derive(Debug)]
struct QuickmoteClientCertVerifier {
    policy: ClientAuthPolicy,
    algorithms: WebPkiSupportedAlgorithms,
}

impl QuickmoteClientCertVerifier {
    const fn new(policy: ClientAuthPolicy, algorithms: WebPkiSupportedAlgorithms) -> Self {
        Self { policy, algorithms }
    }
}

impl ClientCertVerifier for QuickmoteClientCertVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        matches!(self.policy, ClientAuthPolicy::PinnedClientAllowList(_))
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, RustlsError> {
        if end_entity.as_ref().is_empty() {
            return Err(RustlsError::General(
                "client presented an empty leaf certificate".to_string(),
            ));
        }

        match &self.policy {
            ClientAuthPolicy::PinnedClientAllowList(allowed) => {
                let actual = CertificateFingerprint::from_der(end_entity.as_ref());
                if !allowed.contains(&actual) {
                    return Err(RustlsError::General(format!(
                        "client certificate fingerprint {actual} is not in host allowlist"
                    )));
                }
                Ok(ClientCertVerified::assertion())
            }
            ClientAuthPolicy::AcceptAnyClientCert | ClientAuthPolicy::Disabled => {
                Ok(ClientCertVerified::assertion())
            }
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}
