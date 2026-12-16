//! Core media data types, validation, and error definitions.

use std::fmt;

/// Pixel layout of an uncompressed video frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    /// 32-bit packed Blue-Green-Red-Alpha (4 bytes per pixel).
    Bgra8,
    /// 24-bit packed Red-Green-Blue (3 bytes per pixel).
    Rgb24,
    /// Planar 4:2:0 YUV with interleaved UV plane (1.5 bytes per pixel; requires even dimensions).
    Nv12,
}

impl PixelFormat {
    /// Returns the exact byte size required for a single tightly packed frame, or `None` if
    /// dimensions are incompatible with the format (e.g., odd dimensions for NV12) or overflow.
    #[must_use]
    pub fn bytes_per_frame(self, width: u32, height: u32) -> Option<usize> {
        let w = usize::try_from(width).ok()?;
        let h = usize::try_from(height).ok()?;
        match self {
            Self::Bgra8 => w.checked_mul(h)?.checked_mul(4),
            Self::Rgb24 => w.checked_mul(h)?.checked_mul(3),
            Self::Nv12 => {
                if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
                    return None;
                }
                (w / 2).checked_mul(h)?.checked_mul(3)
            }
        }
    }

    /// Returns the FFmpeg `-pix_fmt` identifier corresponding to this pixel format.
    #[must_use]
    pub const fn ffmpeg_pix_fmt(self) -> &'static str {
        match self {
            Self::Bgra8 => "bgra",
            Self::Rgb24 => "rgb24",
            Self::Nv12 => "nv12",
        }
    }
}

/// Validated non-zero video frame dimensions in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VideoDimensions {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
}

impl VideoDimensions {
    /// Creates validated [`VideoDimensions`], rejecting zero dimensions or sizes that would
    /// overflow pixel-count or byte-buffer arithmetic.
    ///
    /// # Errors
    ///
    /// Returns [`MediaError::InvalidDimensions`] when width or height is zero or overflows.
    pub fn new(width: u32, height: u32) -> Result<Self, MediaError> {
        if width == 0 || height == 0 {
            return Err(MediaError::InvalidDimensions {
                width,
                height,
                reason: "width and height must be greater than zero".to_string(),
            });
        }
        if width.checked_mul(height).is_none()
            || PixelFormat::Bgra8.bytes_per_frame(width, height).is_none()
        {
            return Err(MediaError::InvalidDimensions {
                width,
                height,
                reason: "dimensions overflow frame size calculations".to_string(),
            });
        }
        Ok(Self { width, height })
    }
}

/// Monotonic microsecond timestamps marking capture start and completion for a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameTimestamps {
    /// Monotonic timestamp (microseconds) when capture began.
    pub capture_start_us: u64,
    /// Monotonic timestamp (microseconds) when the raw frame became ready.
    pub capture_done_us: u64,
}

impl FrameTimestamps {
    /// Returns capture duration in microseconds using saturating subtraction.
    #[must_use]
    pub const fn capture_duration_us(&self) -> u64 {
        self.capture_done_us.saturating_sub(self.capture_start_us)
    }
}

/// Uncompressed video frame validated against its declared dimensions and [`PixelFormat`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawFrame {
    /// Monotonically increasing frame sequence number.
    pub sequence: u64,
    /// Frame dimensions in pixels.
    pub dimensions: VideoDimensions,
    /// Pixel format of `data`.
    pub pixel_format: PixelFormat,
    /// Capture start and completion timestamps.
    pub timestamps: FrameTimestamps,
    /// Tightly packed raw pixel buffer.
    pub data: Vec<u8>,
}

impl RawFrame {
    /// Constructs a [`RawFrame`] after verifying dimensions and exact payload byte length.
    ///
    /// # Errors
    ///
    /// Returns [`MediaError::InvalidDimensions`] if dimensions are invalid for `pixel_format`, or
    /// [`MediaError::FrameSizeMismatch`] if `data.len()` does not match the expected frame size.
    pub fn new(
        sequence: u64,
        dimensions: VideoDimensions,
        pixel_format: PixelFormat,
        timestamps: FrameTimestamps,
        data: Vec<u8>,
    ) -> Result<Self, MediaError> {
        VideoDimensions::new(dimensions.width, dimensions.height)?;
        let expected = pixel_format
            .bytes_per_frame(dimensions.width, dimensions.height)
            .ok_or_else(|| MediaError::InvalidDimensions {
                width: dimensions.width,
                height: dimensions.height,
                reason: format!(
                    "dimensions are incompatible with pixel format {}",
                    pixel_format.ffmpeg_pix_fmt()
                ),
            })?;
        if data.len() != expected {
            return Err(MediaError::FrameSizeMismatch {
                expected,
                actual: data.len(),
            });
        }
        Ok(Self {
            sequence,
            dimensions,
            pixel_format,
            timestamps,
            data,
        })
    }
}

/// Video codec identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codec {
    /// H.264 / AVC baseline codec.
    H264,
    /// H.265 / HEVC codec.
    Hevc,
    /// AV1 codec.
    Av1,
}

impl Codec {
    /// Returns the canonical lowercase string identifier for this codec.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
            Self::Av1 => "av1",
        }
    }
}

impl fmt::Display for Codec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Video encoder backend implementation category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EncoderBackendKind {
    /// Linux VA-API hardware encoder (`h264_vaapi`).
    VaApi,
    /// NVIDIA NVENC hardware encoder (`h264_nvenc`).
    Nvenc,
    /// macOS VideoToolbox hardware encoder (`h264_videotoolbox`).
    VideoToolbox,
    /// CPU software x264 encoder (`libx264`).
    SoftwareX264,
    /// Deterministic in-memory test encoder.
    Fake,
}

impl EncoderBackendKind {
    /// Returns the canonical lowercase string identifier for this encoder backend.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::VaApi => "vaapi",
            Self::Nvenc => "nvenc",
            Self::VideoToolbox => "videotoolbox",
            Self::SoftwareX264 => "software-x264",
            Self::Fake => "fake",
        }
    }

    /// Returns `true` for hardware-accelerated encoder backends.
    #[must_use]
    pub const fn is_hardware(self) -> bool {
        matches!(self, Self::VaApi | Self::Nvenc | Self::VideoToolbox)
    }

    /// Returns the FFmpeg `-c:v` H.264 encoder name for this backend, or `None` for non-FFmpeg
    /// backends such as [`EncoderBackendKind::Fake`].
    #[must_use]
    pub const fn ffmpeg_encoder_name(self) -> Option<&'static str> {
        match self {
            Self::VaApi => Some("h264_vaapi"),
            Self::Nvenc => Some("h264_nvenc"),
            Self::VideoToolbox => Some("h264_videotoolbox"),
            Self::SoftwareX264 => Some("libx264"),
            Self::Fake => None,
        }
    }
}

impl fmt::Display for EncoderBackendKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Configuration parameters for initializing a video encoder session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncoderConfig {
    /// Encoded video dimensions in pixels.
    pub dimensions: VideoDimensions,
    /// Target frame rate in frames per second.
    pub fps: u32,
    /// Target average bitrate in kilobits per second.
    pub bitrate_kbps: u32,
    /// Keyframe (IDR) interval in frames.
    pub keyframe_interval: u32,
    /// Expected pixel format of incoming raw frames.
    pub input_format: PixelFormat,
    /// Optional VA-API render device path (defaults to `/dev/dri/renderD128` when omitted).
    pub vaapi_device: Option<String>,
}

impl EncoderConfig {
    /// Validates all configuration parameters before spawning or initializing an encoder.
    ///
    /// # Errors
    ///
    /// Returns [`MediaError::InvalidDimensions`] when dimensions are invalid for `input_format`,
    /// or [`MediaError::InvalidConfig`] when rate/GOP/device parameters are invalid.
    pub fn validate(&self) -> Result<(), MediaError> {
        VideoDimensions::new(self.dimensions.width, self.dimensions.height)?;
        if self
            .input_format
            .bytes_per_frame(self.dimensions.width, self.dimensions.height)
            .is_none()
        {
            return Err(MediaError::InvalidDimensions {
                width: self.dimensions.width,
                height: self.dimensions.height,
                reason: format!(
                    "dimensions are incompatible with input pixel format {}",
                    self.input_format.ffmpeg_pix_fmt()
                ),
            });
        }
        if self.fps == 0 {
            return Err(MediaError::InvalidConfig {
                reason: "fps must be greater than zero".to_string(),
            });
        }
        if self.bitrate_kbps == 0 {
            return Err(MediaError::InvalidConfig {
                reason: "bitrate_kbps must be greater than zero".to_string(),
            });
        }
        if self.keyframe_interval == 0 {
            return Err(MediaError::InvalidConfig {
                reason: "keyframe_interval must be greater than zero".to_string(),
            });
        }
        if let Some(ref device) = self.vaapi_device {
            if device.trim().is_empty() {
                return Err(MediaError::InvalidConfig {
                    reason: "vaapi_device must not be empty or whitespace".to_string(),
                });
            }
        }
        Ok(())
    }
}

/// Encoded video packet (single Access Unit) with end-to-end capture/encode timestamps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedPacket {
    /// Sequence number matching the originating [`RawFrame`].
    pub sequence: u64,
    /// Video codec of `payload`.
    pub codec: Codec,
    /// Encoder backend that produced this packet.
    pub backend: EncoderBackendKind,
    /// Whether this packet contains an IDR keyframe.
    pub is_keyframe: bool,
    /// Monotonic timestamp (microseconds) when capture started.
    pub capture_start_us: u64,
    /// Monotonic timestamp (microseconds) when capture completed.
    pub capture_done_us: u64,
    /// Monotonic timestamp (microseconds) when encoding started.
    pub encode_start_us: u64,
    /// Monotonic timestamp (microseconds) when encoding completed.
    pub encode_done_us: u64,
    /// Encoded bitstream payload (Annex-B NAL units for H.264).
    pub payload: Vec<u8>,
}

impl EncodedPacket {
    /// Returns capture duration in microseconds (`capture_done_us - capture_start_us`).
    #[must_use]
    pub const fn capture_duration_us(&self) -> u64 {
        self.capture_done_us.saturating_sub(self.capture_start_us)
    }

    /// Returns encode duration in microseconds (`encode_done_us - encode_start_us`).
    #[must_use]
    pub const fn encode_duration_us(&self) -> u64 {
        self.encode_done_us.saturating_sub(self.encode_start_us)
    }

    /// Returns total capture-to-encoded-packet duration in microseconds
    /// (`encode_done_us - capture_start_us`).
    #[must_use]
    pub const fn total_duration_us(&self) -> u64 {
        self.encode_done_us.saturating_sub(self.capture_start_us)
    }
}

/// Errors returned by media validation, negotiation, and encoding operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaError {
    /// Frame dimensions are zero, incompatible with the pixel format, or overflow arithmetic.
    InvalidDimensions {
        /// Requested width in pixels.
        width: u32,
        /// Requested height in pixels.
        height: u32,
        /// Human-readable explanation of why the dimensions were rejected.
        reason: String,
    },
    /// Raw frame buffer length does not match the expected byte size for its format and dimensions.
    FrameSizeMismatch {
        /// Expected byte count.
        expected: usize,
        /// Actual provided byte count.
        actual: usize,
    },
    /// Encoder configuration contains an invalid parameter.
    InvalidConfig {
        /// Human-readable description of the configuration error.
        reason: String,
    },
    /// Host and peer share no mutually supported video codec.
    NoCommonCodec {
        /// Codecs supported by the host.
        host_codecs: Vec<Codec>,
        /// Codecs offered or supported by the peer.
        peer_codecs: Vec<Codec>,
    },
    /// No encoder backend satisfies the requested selection policy.
    NoSuitableBackend {
        /// Name of the selection policy that failed.
        policy: String,
        /// Human-readable reason no backend could be selected.
        reason: String,
    },
    /// Selected encoder backend cannot be used for the requested operation.
    UnsupportedBackend {
        /// Backend that was rejected.
        backend: EncoderBackendKind,
        /// Explanation of why the backend is unsupported.
        reason: String,
    },
    /// External encoder subprocess failed to start or exited abnormally.
    EncoderProcess {
        /// Diagnostic message from the encoder process.
        message: String,
    },
    /// Underlying I/O failure while communicating with an encoder backend.
    Io {
        /// Diagnostic message describing the I/O failure.
        message: String,
    },
}

impl fmt::Display for MediaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions {
                width,
                height,
                reason,
            } => write!(f, "invalid video dimensions {width}x{height}: {reason}"),
            Self::FrameSizeMismatch { expected, actual } => {
                write!(
                    f,
                    "raw frame size mismatch: expected {expected} bytes, got {actual} bytes"
                )
            }
            Self::InvalidConfig { reason } => write!(f, "invalid encoder configuration: {reason}"),
            Self::NoCommonCodec {
                host_codecs,
                peer_codecs,
            } => write!(
                f,
                "no common video codec between host ({host_codecs:?}) and peer ({peer_codecs:?})"
            ),
            Self::NoSuitableBackend { policy, reason } => {
                write!(
                    f,
                    "no suitable encoder backend for policy `{policy}`: {reason}"
                )
            }
            Self::UnsupportedBackend { backend, reason } => {
                write!(f, "unsupported encoder backend `{backend}`: {reason}")
            }
            Self::EncoderProcess { message } => write!(f, "encoder process failed: {message}"),
            Self::Io { message } => write!(f, "media I/O error: {message}"),
        }
    }
}

impl std::error::Error for MediaError {}
