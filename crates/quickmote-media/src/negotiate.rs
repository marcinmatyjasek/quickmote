//! Codec and hardware-first encoder backend negotiation.

use crate::types::{Codec, EncoderBackendKind, MediaError};

/// Ordered preference for hardware-accelerated H.264 encoder backends.
const HARDWARE_BACKEND_PRIORITY: [EncoderBackendKind; 3] = [
    EncoderBackendKind::VaApi,
    EncoderBackendKind::Nvenc,
    EncoderBackendKind::VideoToolbox,
];

/// Encoder backends and codecs reported as available on the local host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostEncoderCapabilities {
    /// Encoder backends detected on this host.
    pub available_backends: Vec<EncoderBackendKind>,
    /// Video codecs the host can encode.
    pub supported_codecs: Vec<Codec>,
}

/// Policy controlling how [`CodecNegotiator`] selects a codec and encoder backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EncoderSelectionPolicy {
    /// Prefer hardware H.264 (`VaApi` -> `Nvenc` -> `VideoToolbox`), falling back to
    /// `SoftwareX264` when no hardware backend is available.
    AutoHardwareFirst,
    /// Require a hardware H.264 backend and fail if none is available.
    HardwareOnly,
    /// Explicitly require a specific codec and backend combination.
    Manual {
        /// Requested video codec.
        codec: Codec,
        /// Requested encoder backend.
        backend: EncoderBackendKind,
    },
}

/// Outcome of a successful codec and encoder backend negotiation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NegotiatedEncoder {
    /// Selected video codec.
    pub codec: Codec,
    /// Selected encoder backend.
    pub backend: EncoderBackendKind,
    /// `true` when hardware encoding was unavailable and negotiation fell back to software.
    pub fallback_used: bool,
    /// Human-readable explanation of the selection decision.
    pub reason: String,
}

/// Stateless negotiator that intersects host and peer codecs and applies an
/// [`EncoderSelectionPolicy`].
#[derive(Debug, Clone, Copy, Default)]
pub struct CodecNegotiator;

impl CodecNegotiator {
    /// Negotiates a codec and encoder backend from host capabilities, peer-supported codecs, and
    /// the requested [`EncoderSelectionPolicy`].
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`MediaError::NoCommonCodec`] if host and peer share no supported codec (or do not share
    ///   the manually requested codec).
    /// - [`MediaError::NoSuitableBackend`] if no available backend satisfies `policy`.
    /// - [`MediaError::UnsupportedBackend`] if a manually selected backend cannot encode the
    ///   requested codec.
    pub fn negotiate(
        host: &HostEncoderCapabilities,
        peer_codecs: &[Codec],
        policy: &EncoderSelectionPolicy,
    ) -> Result<NegotiatedEncoder, MediaError> {
        Self::negotiate_with_probe(host, peer_codecs, policy, |_| Ok(()))
            .map(|(negotiated, _)| negotiated)
    }

    /// Negotiates a codec and encoder backend while verifying candidate usability via
    /// `probe_backend`.
    ///
    /// Under [`EncoderSelectionPolicy::AutoHardwareFirst`], hardware backends listed in `host`
    /// are probed in preference order (`VaApi` -> `Nvenc` -> `VideoToolbox`) and skipped with a
    /// diagnostic warning if `probe_backend` fails (for example, when FFmpeg lists `h264_vaapi`
    /// without an installed VA-API driver). If no hardware backend succeeds, `SoftwareX264` is
    /// probed and selected with `fallback_used = true`.
    ///
    /// Returns the selected [`NegotiatedEncoder`] and diagnostic warnings for any skipped
    /// candidate backends.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`MediaError::NoCommonCodec`] if host and peer share no supported codec (or do not share
    ///   the manually requested codec).
    /// - [`MediaError::NoSuitableBackend`] if no available backend satisfies `policy` and passes
    ///   `probe_backend`.
    /// - [`MediaError::UnsupportedBackend`] if a manually selected backend cannot encode the
    ///   requested codec.
    pub fn negotiate_with_probe<F>(
        host: &HostEncoderCapabilities,
        peer_codecs: &[Codec],
        policy: &EncoderSelectionPolicy,
        mut probe_backend: F,
    ) -> Result<(NegotiatedEncoder, Vec<String>), MediaError>
    where
        F: FnMut(EncoderBackendKind) -> Result<(), String>,
    {
        let common_codecs: Vec<Codec> = host
            .supported_codecs
            .iter()
            .copied()
            .filter(|codec| peer_codecs.contains(codec))
            .collect();

        if common_codecs.is_empty() {
            return Err(MediaError::NoCommonCodec {
                host_codecs: host.supported_codecs.clone(),
                peer_codecs: peer_codecs.to_vec(),
            });
        }

        match policy {
            EncoderSelectionPolicy::Manual { codec, backend } => {
                if !common_codecs.contains(codec) {
                    return Err(MediaError::NoCommonCodec {
                        host_codecs: host.supported_codecs.clone(),
                        peer_codecs: peer_codecs.to_vec(),
                    });
                }
                if *codec != Codec::H264 {
                    return Err(MediaError::UnsupportedBackend {
                        backend: *backend,
                        reason: format!(
                            "backend `{}` only encodes h264 in M1, not `{}`",
                            backend.as_str(),
                            codec.as_str()
                        ),
                    });
                }
                if !host.available_backends.contains(backend) {
                    return Err(MediaError::NoSuitableBackend {
                        policy: "manual".to_string(),
                        reason: format!(
                            "requested backend `{}` is not available on host",
                            backend.as_str()
                        ),
                    });
                }
                if let Err(err) = probe_backend(*backend) {
                    return Err(MediaError::NoSuitableBackend {
                        policy: "manual".to_string(),
                        reason: format!(
                            "requested backend `{}` failed runtime probe: {err}",
                            backend.as_str()
                        ),
                    });
                }
                Ok((
                    NegotiatedEncoder {
                        codec: *codec,
                        backend: *backend,
                        fallback_used: false,
                        reason: format!(
                            "manually selected {} with {} backend",
                            codec.as_str(),
                            backend.as_str()
                        ),
                    },
                    Vec::new(),
                ))
            }
            EncoderSelectionPolicy::AutoHardwareFirst | EncoderSelectionPolicy::HardwareOnly => {
                if !common_codecs.contains(&Codec::H264) {
                    return Err(MediaError::NoSuitableBackend {
                        policy: policy_name(policy).to_string(),
                        reason: format!(
                            "baseline pipeline requires h264, but common codecs are {common_codecs:?}"
                        ),
                    });
                }

                let mut skipped_names = Vec::new();
                let mut warnings = Vec::new();

                for candidate in HARDWARE_BACKEND_PRIORITY {
                    if !host.available_backends.contains(&candidate) {
                        continue;
                    }
                    match probe_backend(candidate) {
                        Ok(()) => {
                            let reason = if skipped_names.is_empty() {
                                format!("selected hardware {} backend for h264", candidate.as_str())
                            } else {
                                format!(
                                    "selected hardware {} backend for h264 (skipped unavailable: {})",
                                    candidate.as_str(),
                                    skipped_names.join(", ")
                                )
                            };
                            return Ok((
                                NegotiatedEncoder {
                                    codec: Codec::H264,
                                    backend: candidate,
                                    fallback_used: false,
                                    reason,
                                },
                                warnings,
                            ));
                        }
                        Err(err) => {
                            skipped_names.push(candidate.as_str());
                            warnings.push(format!(
                                "hardware encoder `{}` failed runtime probe and was skipped: {err}",
                                candidate.as_str()
                            ));
                        }
                    }
                }

                match policy {
                    EncoderSelectionPolicy::AutoHardwareFirst => {
                        if host
                            .available_backends
                            .contains(&EncoderBackendKind::SoftwareX264)
                        {
                            match probe_backend(EncoderBackendKind::SoftwareX264) {
                                Ok(()) => {
                                    let reason = if skipped_names.is_empty() {
                                        "no hardware h264 backend available; fell back to software-x264"
                                            .to_string()
                                    } else {
                                        format!(
                                            "hardware h264 backend(s) unavailable ({}); fell back to software-x264",
                                            skipped_names.join(", ")
                                        )
                                    };
                                    Ok((
                                        NegotiatedEncoder {
                                            codec: Codec::H264,
                                            backend: EncoderBackendKind::SoftwareX264,
                                            fallback_used: true,
                                            reason,
                                        },
                                        warnings,
                                    ))
                                }
                                Err(err) => {
                                    warnings.push(format!(
                                        "software encoder `software-x264` failed runtime probe: {err}"
                                    ));
                                    Err(MediaError::NoSuitableBackend {
                                        policy: "auto-hardware-first".to_string(),
                                        reason: format!(
                                            "no usable h264 encoder backend passed runtime probe: {}",
                                            warnings.join("; ")
                                        ),
                                    })
                                }
                            }
                        } else if warnings.is_empty() {
                            Err(MediaError::NoSuitableBackend {
                                policy: "auto-hardware-first".to_string(),
                                reason:
                                    "neither hardware h264 backends nor software-x264 are available"
                                        .to_string(),
                            })
                        } else {
                            Err(MediaError::NoSuitableBackend {
                                policy: "auto-hardware-first".to_string(),
                                reason: format!(
                                    "no usable h264 encoder backend available: {}",
                                    warnings.join("; ")
                                ),
                            })
                        }
                    }
                    EncoderSelectionPolicy::HardwareOnly => {
                        let reason = if warnings.is_empty() {
                            "no hardware h264 backend (vaapi, nvenc, videotoolbox) available"
                                .to_string()
                        } else {
                            format!(
                                "no usable hardware h264 backend available: {}",
                                warnings.join("; ")
                            )
                        };
                        Err(MediaError::NoSuitableBackend {
                            policy: "hardware-only".to_string(),
                            reason,
                        })
                    }
                    EncoderSelectionPolicy::Manual { .. } => unreachable!(),
                }
            }
        }
    }
}

const fn policy_name(policy: &EncoderSelectionPolicy) -> &'static str {
    match policy {
        EncoderSelectionPolicy::AutoHardwareFirst => "auto-hardware-first",
        EncoderSelectionPolicy::HardwareOnly => "hardware-only",
        EncoderSelectionPolicy::Manual { .. } => "manual",
    }
}
