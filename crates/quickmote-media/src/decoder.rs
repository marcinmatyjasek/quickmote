//! Video decoder trait, hardware-first FFmpeg H.264 decoder adapter, and deterministic fake decoder.

use std::collections::VecDeque;
use std::fmt;
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::h264::{contains_keyframe, parse_annex_b_nals};
use crate::types::{
    Codec, EncodedPacket, EncoderBackendKind, MediaError, PixelFormat, VideoDimensions,
};

/// Video decoder backend implementation category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecoderBackendKind {
    /// macOS VideoToolbox hardware decoder (`-hwaccel videotoolbox`).
    VideoToolbox,
    /// Linux VA-API hardware decoder (`-hwaccel vaapi`).
    VaApi,
    /// NVIDIA CUDA/NVDEC hardware decoder (`-hwaccel cuda`).
    Nvdec,
    /// CPU software H.264 decoder.
    SoftwareH264,
    /// Deterministic in-memory test decoder.
    Fake,
}

impl DecoderBackendKind {
    /// Returns the canonical lowercase string identifier for this decoder backend.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::VideoToolbox => "videotoolbox",
            Self::VaApi => "vaapi",
            Self::Nvdec => "nvdec",
            Self::SoftwareH264 => "software-h264",
            Self::Fake => "fake",
        }
    }

    /// Returns `true` for hardware-accelerated decoder backends.
    #[must_use]
    pub const fn is_hardware(self) -> bool {
        matches!(self, Self::VideoToolbox | Self::VaApi | Self::Nvdec)
    }

    /// Returns the FFmpeg `-hwaccel` option value for this backend, or `None` for software/fake
    /// backends.
    #[must_use]
    pub const fn ffmpeg_hwaccel_name(self) -> Option<&'static str> {
        match self {
            Self::VideoToolbox => Some("videotoolbox"),
            Self::VaApi => Some("vaapi"),
            Self::Nvdec => Some("cuda"),
            Self::SoftwareH264 | Self::Fake => None,
        }
    }
}

impl fmt::Display for DecoderBackendKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Policy controlling how a video decoder backend is selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecoderSelectionPolicy {
    /// Prefer platform hardware decoding (`VideoToolbox` on macOS; `VaApi` -> `Nvdec` on Linux),
    /// falling back to [`DecoderBackendKind::SoftwareH264`] when no hardware decoder is available.
    AutoHardwareFirst,
    /// Always use CPU software H.264 decoding ([`DecoderBackendKind::SoftwareH264`]).
    SoftwareOnly,
    /// Explicitly require the specified decoder backend.
    Manual(DecoderBackendKind),
}

/// Configuration parameters for initializing a video decoder session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecoderConfig {
    /// Expected decoded video dimensions in pixels.
    pub dimensions: VideoDimensions,
    /// Desired pixel format of decoded output frames (typically [`PixelFormat::Bgra8`]).
    pub output_format: PixelFormat,
    /// Backend selection policy.
    pub policy: DecoderSelectionPolicy,
}

impl DecoderConfig {
    /// Validates decoder dimensions and output pixel format compatibility.
    ///
    /// # Errors
    ///
    /// Returns [`MediaError::InvalidDimensions`] when dimensions are zero, overflow frame size
    /// arithmetic, or are incompatible with `output_format`.
    pub fn validate(&self) -> Result<(), MediaError> {
        VideoDimensions::new(self.dimensions.width, self.dimensions.height)?;
        if self
            .output_format
            .bytes_per_frame(self.dimensions.width, self.dimensions.height)
            .is_none()
        {
            return Err(MediaError::InvalidDimensions {
                width: self.dimensions.width,
                height: self.dimensions.height,
                reason: format!(
                    "dimensions are incompatible with output pixel format {}",
                    self.output_format.ffmpeg_pix_fmt()
                ),
            });
        }
        Ok(())
    }
}

/// Decoded uncompressed video frame with capture, encode, and decode timestamps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedFrame {
    /// Sequence number matching the originating encoded packet.
    pub sequence: u64,
    /// Frame dimensions in pixels.
    pub dimensions: VideoDimensions,
    /// Pixel format of `data`.
    pub pixel_format: PixelFormat,
    /// Decoder backend that produced this frame.
    pub backend: DecoderBackendKind,
    /// Whether this frame was decoded from an IDR keyframe.
    pub is_keyframe: bool,
    /// Monotonic timestamp (microseconds) when capture started on the host.
    pub capture_start_us: u64,
    /// Monotonic timestamp (microseconds) when capture completed on the host.
    pub capture_done_us: u64,
    /// Monotonic timestamp (microseconds) when encoding started on the host.
    pub encode_start_us: u64,
    /// Monotonic timestamp (microseconds) when encoding completed on the host.
    pub encode_done_us: u64,
    /// Monotonic timestamp (microseconds) when decoding started on the client.
    pub decode_start_us: u64,
    /// Monotonic timestamp (microseconds) when decoding completed on the client.
    pub decode_done_us: u64,
    /// Tightly packed decoded pixel buffer whose length matches `dimensions` and `pixel_format`.
    pub data: Vec<u8>,
}

impl DecodedFrame {
    /// Validates that `dimensions`, `pixel_format`, and `data.len()` are mutually consistent.
    ///
    /// # Errors
    ///
    /// Returns [`MediaError::InvalidDimensions`] when dimensions are invalid for `pixel_format`,
    /// or [`MediaError::FrameSizeMismatch`] when `data.len()` does not match the expected frame
    /// byte count.
    pub fn validate(&self) -> Result<(), MediaError> {
        VideoDimensions::new(self.dimensions.width, self.dimensions.height)?;
        let expected = self
            .pixel_format
            .bytes_per_frame(self.dimensions.width, self.dimensions.height)
            .ok_or_else(|| MediaError::InvalidDimensions {
                width: self.dimensions.width,
                height: self.dimensions.height,
                reason: format!(
                    "dimensions are incompatible with pixel format {}",
                    self.pixel_format.ffmpeg_pix_fmt()
                ),
            })?;
        if self.data.len() != expected {
            return Err(MediaError::FrameSizeMismatch {
                expected,
                actual: self.data.len(),
            });
        }
        Ok(())
    }

    /// Returns decode duration in microseconds (`decode_done_us - decode_start_us`).
    #[must_use]
    pub const fn decode_duration_us(&self) -> u64 {
        self.decode_done_us.saturating_sub(self.decode_start_us)
    }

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
}

/// Parses the stdout of `ffmpeg -hide_banner -hwaccels` into deduplicated hardware
/// [`DecoderBackendKind`] entries.
///
/// Recognized FFmpeg hwaccel names:
/// - `videotoolbox` -> [`DecoderBackendKind::VideoToolbox`]
/// - `vaapi` -> [`DecoderBackendKind::VaApi`]
/// - `cuda` -> [`DecoderBackendKind::Nvdec`]
#[must_use]
pub fn parse_ffmpeg_hwaccels_output(output: &str) -> Vec<DecoderBackendKind> {
    let mut backends = Vec::new();
    for line in output.lines() {
        let token = line.trim();
        let mapped = match token {
            "videotoolbox" => Some(DecoderBackendKind::VideoToolbox),
            "vaapi" => Some(DecoderBackendKind::VaApi),
            "cuda" => Some(DecoderBackendKind::Nvdec),
            _ => None,
        };
        if let Some(kind) = mapped {
            if !backends.contains(&kind) {
                backends.push(kind);
            }
        }
    }
    backends
}

const fn preferred_hw_decoder_backends() -> [DecoderBackendKind; 3] {
    if cfg!(target_os = "macos") {
        [
            DecoderBackendKind::VideoToolbox,
            DecoderBackendKind::VaApi,
            DecoderBackendKind::Nvdec,
        ]
    } else {
        [
            DecoderBackendKind::VaApi,
            DecoderBackendKind::Nvdec,
            DecoderBackendKind::VideoToolbox,
        ]
    }
}

/// Selects a [`DecoderBackendKind`] according to `policy` and the list of available hardware
/// accelerators.
///
/// Under [`DecoderSelectionPolicy::AutoHardwareFirst`], macOS prefers
/// [`DecoderBackendKind::VideoToolbox`] while Linux and other platforms prefer
/// [`DecoderBackendKind::VaApi`] followed by [`DecoderBackendKind::Nvdec`], falling back to
/// [`DecoderBackendKind::SoftwareH264`] if no hardware accelerator is available.
///
/// # Errors
///
/// Returns [`MediaError::NoSuitableBackend`] when [`DecoderSelectionPolicy::Manual`] requests a
/// hardware backend that is not present in `available_hw`.
pub fn select_decoder_backend(
    policy: DecoderSelectionPolicy,
    available_hw: &[DecoderBackendKind],
) -> Result<DecoderBackendKind, MediaError> {
    match policy {
        DecoderSelectionPolicy::SoftwareOnly => Ok(DecoderBackendKind::SoftwareH264),
        DecoderSelectionPolicy::Manual(backend) => {
            if backend.is_hardware() && !available_hw.contains(&backend) {
                return Err(MediaError::NoSuitableBackend {
                    policy: "manual".to_string(),
                    reason: format!(
                        "requested hardware decoder backend `{}` is not available",
                        backend.as_str()
                    ),
                });
            }
            Ok(backend)
        }
        DecoderSelectionPolicy::AutoHardwareFirst => {
            for candidate in preferred_hw_decoder_backends() {
                if available_hw.contains(&candidate) {
                    return Ok(candidate);
                }
            }

            Ok(DecoderBackendKind::SoftwareH264)
        }
    }
}

/// Builds the low-latency FFmpeg CLI argument list for decoding raw Annex-B H.264 from stdin
/// (`pipe:0`) and writing tightly packed raw frames to stdout (`pipe:1`).
///
/// Uses `-flags low_delay` with minimal probing (`-probesize 32 -analyzeduration 0
/// -fpsprobesize 0`) instead of `-fflags nobuffer` because `AVFMT_FLAG_NOBUFFER` discards packets
/// consumed during stream probing on non-seekable raw H.264 pipes in modern FFmpeg releases.
///
/// # Errors
///
/// Returns [`MediaError::InvalidDimensions`] if `config` fails validation, or
/// [`MediaError::NoSuitableBackend`] if `backend` is [`DecoderBackendKind::Fake`].
pub fn build_ffmpeg_decoder_args(
    backend: DecoderBackendKind,
    config: &DecoderConfig,
) -> Result<Vec<String>, MediaError> {
    build_ffmpeg_decoder_args_for_codec(backend, config, Codec::H264)
}

/// Builds deterministic `ffmpeg` command-line arguments for decoding Annex-B H.264 or HEVC
/// Access Units from `pipe:0` into tightly packed raw frames (`bgra` or `nv12`) on `pipe:1`.
///
/// # Errors
///
/// Returns [`MediaError::InvalidDimensions`] if `config` fails validation, or
/// [`MediaError::NoSuitableBackend`] if `backend` is [`DecoderBackendKind::Fake`].
pub fn build_ffmpeg_decoder_args_for_codec(
    backend: DecoderBackendKind,
    config: &DecoderConfig,
    codec: Codec,
) -> Result<Vec<String>, MediaError> {
    config.validate()?;

    if backend == DecoderBackendKind::Fake {
        return Err(MediaError::NoSuitableBackend {
            policy: "ffmpeg-decoder".to_string(),
            reason: "fake decoder does not spawn ffmpeg".to_string(),
        });
    }

    let mut args = vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-flags".to_string(),
        "low_delay".to_string(),
        "-probesize".to_string(),
        "32".to_string(),
        "-analyzeduration".to_string(),
        "0".to_string(),
        "-fpsprobesize".to_string(),
        "0".to_string(),
    ];

    if let Some(hwaccel) = backend.ffmpeg_hwaccel_name() {
        args.push("-hwaccel".to_string());
        args.push(hwaccel.to_string());
    }

    args.extend([
        "-thread_type".to_string(),
        "slice".to_string(),
        "-f".to_string(),
        codec.as_str().to_string(),
        "-i".to_string(),
        "pipe:0".to_string(),
        "-fps_mode".to_string(),
        "passthrough".to_string(),
        "-f".to_string(),
        "rawvideo".to_string(),
        "-pix_fmt".to_string(),
        config.output_format.ffmpeg_pix_fmt().to_string(),
        "-s".to_string(),
        format!("{}x{}", config.dimensions.width, config.dimensions.height),
        "pipe:1".to_string(),
    ]);

    Ok(args)
}

/// Video decoder interface accepting encoded [`EncodedPacket`] access units and emitting
/// uncompressed [`DecodedFrame`] outputs.
pub trait VideoDecoder: Send {
    /// Returns the active decoder backend kind.
    fn backend(&self) -> DecoderBackendKind;

    /// Returns `true` if the active decoder backend uses hardware acceleration.
    fn is_hardware(&self) -> bool {
        self.backend().is_hardware()
    }

    /// Submits an encoded packet for decoding and returns any decoded frames ready immediately.
    ///
    /// # Errors
    ///
    /// Returns an error if the packet codec/payload is invalid or the underlying decoder fails.
    fn decode(&mut self, packet: &EncodedPacket) -> Result<Vec<DecodedFrame>, MediaError>;

    /// Polls for any decoded frames that completed asynchronously since the previous
    /// [`decode`](Self::decode) call without blocking.
    ///
    /// Synchronous decoders emit frames directly from [`decode`](Self::decode) and inherit this
    /// default empty implementation.
    ///
    /// # Errors
    ///
    /// Returns an error if the underlying decoder encounters an I/O or process failure while
    /// reading decoded output.
    fn try_recv_decoded(&mut self) -> Result<Vec<DecodedFrame>, MediaError> {
        Ok(Vec::new())
    }

    /// Returns `true` when encoded packets have been submitted whose decoded frames have not yet
    /// been drained.
    fn has_pending_frames(&self) -> bool {
        false
    }

    /// Flushes any buffered frames from the decoder and returns all remaining decoded frames.
    ///
    /// # Errors
    ///
    /// Returns an error if the decoder fails while flushing or shutting down.
    fn flush(&mut self) -> Result<Vec<DecodedFrame>, MediaError>;
}

/// Validates that an incoming [`EncodedPacket`] carries Annex-B NAL units for `expected_codec`.
fn validate_encoded_packet(
    packet: &EncodedPacket,
    expected_codec: Codec,
) -> Result<(), MediaError> {
    if packet.codec != expected_codec {
        return Err(MediaError::InvalidConfig {
            reason: format!(
                "{expected_codec} decoder cannot decode packet with codec `{}`",
                packet.codec
            ),
        });
    }
    if parse_annex_b_nals(&packet.payload).is_empty() {
        return Err(MediaError::InvalidConfig {
            reason: format!(
                "encoded packet payload contains no valid Annex-B {expected_codec} NAL units"
            ),
        });
    }
    Ok(())
}

/// Validates that an incoming [`EncodedPacket`] carries H.264 Annex-B NAL units.
fn validate_h264_packet(packet: &EncodedPacket) -> Result<(), MediaError> {
    validate_encoded_packet(packet, Codec::H264)
}

/// Deterministic in-memory H.264 decoder for fast pipeline testing without spawning external
/// processes.
///
/// Mirrors real H.264 decoder synchronization behavior:
/// - Rejects non-H.264 packets or payloads containing no Annex-B NAL units.
/// - Returns `Ok(Vec::new())` for non-keyframes received prior to the first IDR keyframe.
/// - Once an IDR keyframe has been seen, emits one [`DecodedFrame`] per packet whose pixel buffer
///   has the exact expected byte length for `config.dimensions` and `config.output_format`.
///   The first 8 bytes (when the frame buffer is at least 8 bytes) store `packet.sequence` in
///   big-endian order, and all remaining bytes carry a deterministic non-zero pattern derived
///   from the byte offset and `packet.sequence` so end-to-end tests can verify pixel integrity.
#[derive(Debug, Clone)]
pub struct FakeVideoDecoder {
    config: DecoderConfig,
    bytes_per_frame: usize,
    seen_keyframe: bool,
    simulated_decode_us: u64,
}

impl FakeVideoDecoder {
    /// Creates a new [`FakeVideoDecoder`] after validating `config`.
    ///
    /// # Errors
    ///
    /// Returns [`MediaError`] if `config.validate()` fails.
    pub fn new(config: DecoderConfig) -> Result<Self, MediaError> {
        config.validate()?;
        let bytes_per_frame = config
            .output_format
            .bytes_per_frame(config.dimensions.width, config.dimensions.height)
            .ok_or_else(|| MediaError::InvalidDimensions {
                width: config.dimensions.width,
                height: config.dimensions.height,
                reason: format!(
                    "dimensions are incompatible with output pixel format {}",
                    config.output_format.ffmpeg_pix_fmt()
                ),
            })?;
        Ok(Self {
            config,
            bytes_per_frame,
            seen_keyframe: false,
            simulated_decode_us: 500,
        })
    }

    /// Sets the deterministic simulated decode latency in microseconds added to each emitted
    /// frame's timestamps.
    #[must_use]
    pub const fn with_simulated_decode_us(mut self, simulated_decode_us: u64) -> Self {
        self.simulated_decode_us = simulated_decode_us;
        self
    }
}

impl VideoDecoder for FakeVideoDecoder {
    fn backend(&self) -> DecoderBackendKind {
        DecoderBackendKind::Fake
    }

    fn decode(&mut self, packet: &EncodedPacket) -> Result<Vec<DecodedFrame>, MediaError> {
        validate_h264_packet(packet)?;

        let is_keyframe = packet.is_keyframe || contains_keyframe(&packet.payload);
        if !self.seen_keyframe {
            if !is_keyframe {
                return Ok(Vec::new());
            }
            self.seen_keyframe = true;
        }

        let mut data = vec![0u8; self.bytes_per_frame];
        let seq_bytes = packet.sequence.to_be_bytes();
        let header_len = seq_bytes.len().min(data.len());
        data[..header_len].copy_from_slice(&seq_bytes[..header_len]);
        for (idx, byte) in data.iter_mut().enumerate().skip(header_len) {
            let v = ((idx as u64)
                .wrapping_add(packet.sequence.wrapping_mul(17))
                .wrapping_add(1)
                & 0xFF) as u8;
            *byte = if v == 0 { 1 } else { v };
        }

        let decode_start_us = packet.encode_done_us;
        let decode_done_us = decode_start_us.saturating_add(self.simulated_decode_us);

        Ok(vec![DecodedFrame {
            sequence: packet.sequence,
            dimensions: self.config.dimensions,
            pixel_format: self.config.output_format,
            backend: DecoderBackendKind::Fake,
            is_keyframe,
            capture_start_us: packet.capture_start_us,
            capture_done_us: packet.capture_done_us,
            encode_start_us: packet.encode_start_us,
            encode_done_us: packet.encode_done_us,
            decode_start_us,
            decode_done_us,
            data,
        }])
    }

    fn flush(&mut self) -> Result<Vec<DecodedFrame>, MediaError> {
        Ok(Vec::new())
    }
}

/// Minimal Annex-B H.264 Access Unit Delimiter (NAL type 9, `primary_pic_type = 7`).
///
/// Appending an AUD after each access unit written to `ffmpeg -f h264 -i pipe:0` lets FFmpeg's
/// `h264_parser` close the current access unit immediately instead of waiting for packet N+1 on
/// static screens.
const H264_ANNEX_B_AUD: [u8; 6] = [0x00, 0x00, 0x00, 0x01, 0x09, 0xF0];

/// Minimal Annex-B HEVC Access Unit Delimiter (NAL type 35, `pic_type = 2`).
///
/// Appending an AUD after each access unit written to `ffmpeg -f hevc -i pipe:0` lets FFmpeg's
/// `hevc_parser` close the current access unit immediately instead of waiting for packet N+1.
const HEVC_ANNEX_B_AUD: [u8; 7] = [0x00, 0x00, 0x00, 0x01, 0x46, 0x01, 0x50];

/// Minimal single-slice 320x180 yuv420p Baseline (Level 3.0) Annex-B H.264 IDR keyframe
/// (SPS + PPS + single IDR slice) used for runtime FFmpeg hardware decoder probing across
/// VideoToolbox, VA-API, NVDEC/CUDA, and software H.264 without requiring an H.264 encoder.
const PROBE_H264_IDR_320X180: &[u8] = &[
    0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xC0, 0x1E, 0xD9, 0x01, 0x41, 0x9F, 0x9F, 0x01, 0x10, 0x00,
    0x00, 0x03, 0x00, 0x10, 0x00, 0x00, 0x03, 0x03, 0x20, 0xF1, 0x62, 0xE4, 0x80, 0x00, 0x00, 0x00,
    0x01, 0x68, 0xCB, 0x83, 0xCB, 0x20, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x0A, 0xF2, 0x62, 0x80,
    0x00, 0xA7, 0xBC, 0x9C, 0x9C, 0x9C, 0x9C, 0x9C, 0x9C, 0x9C, 0x9C, 0x9C, 0x9C, 0x9C, 0x9C, 0x9C,
    0x9C, 0x9C, 0x9C, 0x9C, 0x9C, 0x9D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75,
    0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7,
    0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D,
    0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75,
    0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7,
    0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D,
    0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75,
    0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7,
    0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D,
    0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75,
    0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x5E,
];

/// Minimal single-slice 320x180 yuv420p Main (Level 2.0) Annex-B HEVC IDR keyframe
/// (VPS + SPS + PPS + single IDR_N_LP slice) used for runtime FFmpeg hardware HEVC decoder
/// probing across VideoToolbox, VA-API, NVDEC/CUDA, and software HEVC.
const PROBE_HEVC_IDR_320X180: &[u8] = &[
    0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0C, 0x01, 0xFF, 0xFF, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00,
    0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x3C, 0x95, 0x98, 0x09, 0x00, 0x00, 0x00, 0x01,
    0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03,
    0x00, 0x3C, 0xA0, 0x0A, 0x08, 0x0B, 0x9F, 0x79, 0x65, 0x66, 0x92, 0x4C, 0xAF, 0x01, 0x68, 0x08,
    0x00, 0x00, 0x03, 0x00, 0x08, 0x00, 0x00, 0x03, 0x00, 0xC8, 0x40, 0x00, 0x00, 0x00, 0x01, 0x44,
    0x01, 0xC1, 0x71, 0xA3, 0x12, 0x00, 0x00, 0x01, 0x28, 0x01, 0xAF, 0x0B, 0x59, 0x3A, 0x20, 0xFA,
    0xA3, 0xFF, 0xE9, 0x32, 0x5F, 0xA4, 0xF9, 0x0B, 0xBA, 0x6D, 0x9C, 0x06, 0x11, 0x4B, 0xAB, 0xCC,
    0xFC, 0x07, 0xF8, 0xF7, 0x5F, 0x53, 0xC0, 0x93, 0x00, 0x00, 0x03, 0x00, 0x6E, 0x80, 0x00, 0x5D,
    0x80, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x32, 0xE0,
];

/// Runs a lightweight single-frame H.264 decode probe through `ffmpeg` to verify that `backend`
/// can initialize its hardware device and emit a decoded frame at runtime on the current host.
///
/// This distinguishes accelerators merely compiled into `ffmpeg` (such as `vaapi` on stock Linux
/// packages running on NVIDIA-only hosts) from backends whose GPU drivers and render devices
/// actually initialize cleanly.
///
/// # Errors
///
/// Returns [`MediaError::NoSuitableBackend`] if `backend` is [`DecoderBackendKind::Fake`], or
/// [`MediaError::EncoderProcess`] / [`MediaError::Io`] if `ffmpeg` fails to initialize or decode
/// the probe keyframe.
pub fn probe_ffmpeg_decoder_usable(backend: DecoderBackendKind) -> Result<(), MediaError> {
    probe_ffmpeg_decoder_usable_for_codec(backend, Codec::H264)
}

/// Runs a lightweight single-frame decode probe through `ffmpeg` for `codec` ([`Codec::H264`] or
/// [`Codec::Hevc`]) to verify that `backend` can initialize its decoder and emit a decoded frame
/// at runtime on the current host.
///
/// # Errors
///
/// Returns [`MediaError::NoSuitableBackend`] if `backend` is [`DecoderBackendKind::Fake`],
/// [`MediaError::InvalidConfig`] if `codec` is not supported by the FFmpeg decoder probe, or
/// [`MediaError::EncoderProcess`] / [`MediaError::Io`] if `ffmpeg` fails to initialize or decode
/// the probe keyframe.
pub fn probe_ffmpeg_decoder_usable_for_codec(
    backend: DecoderBackendKind,
    codec: Codec,
) -> Result<(), MediaError> {
    if backend == DecoderBackendKind::Fake {
        return Err(MediaError::NoSuitableBackend {
            policy: "ffmpeg-decoder-probe".to_string(),
            reason: "fake decoder does not use ffmpeg".to_string(),
        });
    }

    let probe_payload = match codec {
        Codec::H264 => PROBE_H264_IDR_320X180,
        Codec::Hevc => PROBE_HEVC_IDR_320X180,
        Codec::Av1 => {
            return Err(MediaError::InvalidConfig {
                reason: "ffmpeg decoder probe supports h264 and hevc codecs only".to_string(),
            });
        }
    };

    let dimensions = VideoDimensions::new(320, 180)?;
    let probe_config = DecoderConfig {
        dimensions,
        output_format: PixelFormat::Bgra8,
        policy: DecoderSelectionPolicy::Manual(backend),
    };
    let probe_packet = EncodedPacket {
        sequence: 0,
        codec,
        backend: EncoderBackendKind::SoftwareX264,
        is_keyframe: true,
        capture_start_us: 0,
        capture_done_us: 0,
        encode_start_us: 0,
        encode_done_us: 0,
        payload: probe_payload.to_vec(),
    };

    let mut decoder = FfmpegH264Decoder::with_backend_and_codec(backend, probe_config, codec)?;
    let mut frames = decoder.decode(&probe_packet)?;
    frames.extend(decoder.flush()?);

    if frames.is_empty() {
        return Err(MediaError::EncoderProcess {
            message: format!(
                "ffmpeg decoder ({backend}, {codec}) probe produced no decoded frames"
            ),
        });
    }

    Ok(())
}

/// Probes the local `ffmpeg` binary (`ffmpeg -hide_banner -hwaccels`) to discover available
/// hardware decoder accelerators.
///
/// Returns an empty `Vec` if `ffmpeg` is not installed or exits unsuccessfully.
#[must_use]
pub fn probe_ffmpeg_hwaccels() -> Vec<DecoderBackendKind> {
    let Ok(output) = Command::new("ffmpeg")
        .args(["-hide_banner", "-hwaccels"])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_ffmpeg_hwaccels_output(&stdout)
}

#[derive(Debug, Clone, Copy)]
struct PendingPacket {
    sequence: u64,
    is_keyframe: bool,
    capture_start_us: u64,
    capture_done_us: u64,
    encode_start_us: u64,
    encode_done_us: u64,
    decode_start_instant: Instant,
}

struct StampedDecodedFrame {
    data: Vec<u8>,
    done_instant: Instant,
}

/// Maximum age for an unfulfilled `pending_packets` entry before assuming FFmpeg silently dropped
/// a corrupt packet, preventing permanent 100 Hz idle polling when no decoded frame ever arrives.
const PENDING_PACKET_STALE_TIMEOUT: Duration = Duration::from_secs(2);

/// Hardware or software H.264 decoder backed by a streaming `ffmpeg` child process.
///
/// Annex-B H.264 Access Units are written to `ffmpeg`'s stdin pipe while a dedicated background
/// reader thread reads tightly packed raw frames of exact `bytes_per_frame` size from stdout to
/// prevent OS pipe deadlocks and record accurate monotonic per-frame decode completion timestamps.
pub struct FfmpegH264Decoder {
    backend: DecoderBackendKind,
    codec: Codec,
    config: DecoderConfig,
    base_instant: Instant,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    frame_rx: Receiver<Result<StampedDecodedFrame, String>>,
    stdout_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<String>>,
    pending_packets: VecDeque<PendingPacket>,
    last_submitted: Option<PendingPacket>,
    seen_keyframe: bool,
    finished: bool,
}

impl fmt::Debug for FfmpegH264Decoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FfmpegH264Decoder")
            .field("backend", &self.backend)
            .field("config", &self.config)
            .field("pending_packets", &self.pending_packets.len())
            .field("seen_keyframe", &self.seen_keyframe)
            .field("finished", &self.finished)
            .finish()
    }
}

impl FfmpegH264Decoder {
    /// Creates an [`FfmpegH264Decoder`] by probing hardware accelerators at runtime and selecting a
    /// backend according to `config.policy`.
    ///
    /// Under [`DecoderSelectionPolicy::AutoHardwareFirst`], each compiled-in hardware accelerator
    /// is verified in platform preference order via [`probe_ffmpeg_decoder_usable`] so broken
    /// drivers (for example, `vaapi` on an NVIDIA-only Linux host) are skipped in favor of the
    /// next working hardware accelerator (such as `cuda`), falling back to
    /// [`DecoderBackendKind::SoftwareH264`] if no hardware accelerator is usable at runtime.
    ///
    /// # Errors
    ///
    /// Returns [`MediaError::InvalidDimensions`] if `config` is invalid,
    /// [`MediaError::NoSuitableBackend`] if the policy selects an unavailable or unsupported
    /// backend, or [`MediaError::EncoderProcess`] if spawning or probing `ffmpeg` fails.
    pub fn new(config: DecoderConfig) -> Result<Self, MediaError> {
        Self::new_with_codec(config, Codec::H264)
    }

    /// Creates an [`FfmpegH264Decoder`] for the requested `codec` (`H264` or `Hevc`) by probing
    /// hardware accelerators at runtime and selecting a backend according to `config.policy`.
    ///
    /// # Errors
    ///
    /// Returns [`MediaError::InvalidDimensions`] if `config` is invalid,
    /// [`MediaError::NoSuitableBackend`] if the policy selects an unavailable or unsupported
    /// backend, or [`MediaError::EncoderProcess`] if spawning or probing `ffmpeg` fails.
    pub fn new_with_codec(config: DecoderConfig, codec: Codec) -> Result<Self, MediaError> {
        config.validate()?;

        match config.policy {
            DecoderSelectionPolicy::SoftwareOnly => {
                Self::with_backend_and_codec(DecoderBackendKind::SoftwareH264, config, codec)
            }
            DecoderSelectionPolicy::Manual(backend) => {
                let available_hw = if backend.is_hardware() {
                    probe_ffmpeg_hwaccels()
                } else {
                    Vec::new()
                };
                let selected = select_decoder_backend(config.policy, &available_hw)?;
                if selected.is_hardware() {
                    probe_ffmpeg_decoder_usable_for_codec(selected, codec)?;
                }
                Self::with_backend_and_codec(selected, config, codec)
            }
            DecoderSelectionPolicy::AutoHardwareFirst => {
                let available_hw = probe_ffmpeg_hwaccels();
                for candidate in preferred_hw_decoder_backends() {
                    if !available_hw.contains(&candidate) {
                        continue;
                    }
                    if probe_ffmpeg_decoder_usable_for_codec(candidate, codec).is_ok() {
                        if let Ok(decoder) =
                            Self::with_backend_and_codec(candidate, config.clone(), codec)
                        {
                            return Ok(decoder);
                        }
                    }
                }
                Self::with_backend_and_codec(DecoderBackendKind::SoftwareH264, config, codec)
            }
        }
    }

    /// Spawns an `ffmpeg` H.264 decoder subprocess explicitly configured for `backend` and `config`.
    ///
    /// # Errors
    ///
    /// Returns [`MediaError::InvalidDimensions`] or [`MediaError::NoSuitableBackend`] if arguments
    /// cannot be built, or [`MediaError::EncoderProcess`] if spawning `ffmpeg` fails.
    pub fn with_backend(
        backend: DecoderBackendKind,
        config: DecoderConfig,
    ) -> Result<Self, MediaError> {
        Self::with_backend_and_codec(backend, config, Codec::H264)
    }

    /// Spawns an `ffmpeg` decoder subprocess explicitly configured for `backend`, `config`, and
    /// `codec` (`H264` or `Hevc`).
    ///
    /// # Errors
    ///
    /// Returns [`MediaError::InvalidDimensions`] or [`MediaError::NoSuitableBackend`] if arguments
    /// cannot be built, or [`MediaError::EncoderProcess`] if spawning `ffmpeg` fails.
    pub fn with_backend_and_codec(
        backend: DecoderBackendKind,
        config: DecoderConfig,
        codec: Codec,
    ) -> Result<Self, MediaError> {
        let args = build_ffmpeg_decoder_args_for_codec(backend, &config, codec)?;
        let bytes_per_frame = config
            .output_format
            .bytes_per_frame(config.dimensions.width, config.dimensions.height)
            .ok_or_else(|| MediaError::InvalidDimensions {
                width: config.dimensions.width,
                height: config.dimensions.height,
                reason: format!(
                    "dimensions are incompatible with output pixel format {}",
                    config.output_format.ffmpeg_pix_fmt()
                ),
            })?;

        let mut child = Command::new("ffmpeg")
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| MediaError::EncoderProcess {
                message: format!("failed to spawn ffmpeg decoder ({backend}): {err}"),
            })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| MediaError::EncoderProcess {
                message: "failed to acquire ffmpeg decoder stdin pipe".to_string(),
            })?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| MediaError::EncoderProcess {
                message: "failed to acquire ffmpeg decoder stdout pipe".to_string(),
            })?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| MediaError::EncoderProcess {
                message: "failed to acquire ffmpeg decoder stderr pipe".to_string(),
            })?;

        let (frame_tx, frame_rx) = mpsc::channel();
        let stdout_thread = thread::spawn(move || {
            // Reusable 64 KiB read scratch avoids zero-initializing `bytes_per_frame`
            // (up to ~29.5 MB for 5120x1440 BGRA) on every decoded frame without `unsafe`.
            let mut scratch = vec![0u8; 64 * 1024];
            loop {
                let mut frame_buf = Vec::with_capacity(bytes_per_frame);
                let mut eof = false;

                while frame_buf.len() < bytes_per_frame {
                    let remaining = bytes_per_frame - frame_buf.len();
                    let to_read = remaining.min(scratch.len());
                    match stdout.read(&mut scratch[..to_read]) {
                        Ok(0) => {
                            eof = true;
                            break;
                        }
                        Ok(n) => {
                            frame_buf.extend_from_slice(&scratch[..n]);
                        }
                        Err(err) => {
                            let _ = frame_tx.send(Err(err.to_string()));
                            return;
                        }
                    }
                }

                if eof {
                    if !frame_buf.is_empty() {
                        let filled = frame_buf.len();
                        let _ = frame_tx.send(Err(format!(
                            "truncated raw frame from ffmpeg decoder stdout: got {filled} of {bytes_per_frame} bytes"
                        )));
                    }
                    break;
                }

                let done_instant = Instant::now();
                if frame_tx
                    .send(Ok(StampedDecodedFrame {
                        data: frame_buf,
                        done_instant,
                    }))
                    .is_err()
                {
                    return;
                }
            }
        });

        let stderr_thread = thread::spawn(move || {
            let mut captured = String::new();
            let _ = stderr.read_to_string(&mut captured);
            captured
        });

        Ok(Self {
            backend,
            codec,
            config,
            base_instant: Instant::now(),
            child: Some(child),
            stdin: Some(stdin),
            frame_rx,
            stdout_thread: Some(stdout_thread),
            stderr_thread: Some(stderr_thread),
            pending_packets: VecDeque::new(),
            last_submitted: None,
            seen_keyframe: false,
            finished: false,
        })
    }

    fn drain_ready_frames(&mut self) -> Result<Vec<DecodedFrame>, MediaError> {
        let mut frames = Vec::new();
        loop {
            match self.frame_rx.try_recv() {
                Ok(Ok(raw)) => {
                    frames.push(self.build_decoded_frame(raw));
                }
                Ok(Err(err)) => {
                    return Err(MediaError::Io {
                        message: format!("failed reading ffmpeg decoder stdout: {err}"),
                    });
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        if frames.is_empty() {
            self.pending_packets
                .retain(|pkt| pkt.decode_start_instant.elapsed() <= PENDING_PACKET_STALE_TIMEOUT);
        }
        Ok(frames)
    }

    fn build_decoded_frame(&mut self, raw: StampedDecodedFrame) -> DecodedFrame {
        let meta = self
            .pending_packets
            .pop_front()
            .or(self.last_submitted)
            .unwrap_or(PendingPacket {
                sequence: 0,
                is_keyframe: false,
                capture_start_us: 0,
                capture_done_us: 0,
                encode_start_us: 0,
                encode_done_us: 0,
                decode_start_instant: raw.done_instant,
            });

        let decode_start_us = u64::try_from(
            meta.decode_start_instant
                .saturating_duration_since(self.base_instant)
                .as_micros(),
        )
        .unwrap_or(u64::MAX);
        let decode_done_us = u64::try_from(
            raw.done_instant
                .saturating_duration_since(self.base_instant)
                .as_micros(),
        )
        .unwrap_or(u64::MAX)
        .max(decode_start_us);

        DecodedFrame {
            sequence: meta.sequence,
            dimensions: self.config.dimensions,
            pixel_format: self.config.output_format,
            backend: self.backend,
            is_keyframe: meta.is_keyframe,
            capture_start_us: meta.capture_start_us,
            capture_done_us: meta.capture_done_us,
            encode_start_us: meta.encode_start_us,
            encode_done_us: meta.encode_done_us,
            decode_start_us,
            decode_done_us,
            data: raw.data,
        }
    }

    fn collect_stdin_write_failure(
        &mut self,
        write_err: &std::io::Error,
        sequence: u64,
    ) -> MediaError {
        self.finished = true;
        drop(self.stdin.take());

        if let Some(handle) = self.stdout_thread.take() {
            let _ = handle.join();
        }
        let stderr_text = self
            .stderr_thread
            .take()
            .and_then(|handle| handle.join().ok())
            .unwrap_or_default();

        let status = self.child.take().and_then(|mut child| child.wait().ok());
        let detail = compact_ffmpeg_stderr(&stderr_text);

        if let Some(exit_status) = status {
            if !exit_status.success() {
                return MediaError::EncoderProcess {
                    message: if detail.is_empty() {
                        format!(
                            "ffmpeg decoder ({}) failed ({exit_status}) while writing packet {sequence}: {write_err}",
                            self.backend
                        )
                    } else {
                        format!(
                            "ffmpeg decoder ({}) failed ({exit_status}): {detail}",
                            self.backend
                        )
                    },
                };
            }
        }

        if !detail.is_empty() {
            return MediaError::EncoderProcess {
                message: format!(
                    "ffmpeg decoder ({}) failed on packet {sequence}: {detail}",
                    self.backend
                ),
            };
        }

        MediaError::Io {
            message: format!(
                "failed writing packet {sequence} to ffmpeg decoder stdin: {write_err}"
            ),
        }
    }
}

fn compact_ffmpeg_stderr(stderr_text: &str) -> String {
    stderr_text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" | ")
}

impl VideoDecoder for FfmpegH264Decoder {
    fn backend(&self) -> DecoderBackendKind {
        self.backend
    }

    fn decode(&mut self, packet: &EncodedPacket) -> Result<Vec<DecodedFrame>, MediaError> {
        if self.finished {
            return Err(MediaError::EncoderProcess {
                message: "cannot decode after flush() has been called".to_string(),
            });
        }
        validate_encoded_packet(packet, self.codec)?;

        let is_keyframe =
            packet.is_keyframe || (self.codec == Codec::H264 && contains_keyframe(&packet.payload));
        if !self.seen_keyframe {
            if !is_keyframe {
                return Ok(Vec::new());
            }
            self.seen_keyframe = true;
        }

        let pending = PendingPacket {
            sequence: packet.sequence,
            is_keyframe,
            capture_start_us: packet.capture_start_us,
            capture_done_us: packet.capture_done_us,
            encode_start_us: packet.encode_start_us,
            encode_done_us: packet.encode_done_us,
            decode_start_instant: Instant::now(),
        };

        let Some(stdin) = self.stdin.as_mut() else {
            return Err(MediaError::EncoderProcess {
                message: "ffmpeg decoder stdin pipe is closed".to_string(),
            });
        };

        let trailing_aud: &[u8] = match self.codec {
            Codec::H264 => &H264_ANNEX_B_AUD,
            Codec::Hevc => &HEVC_ANNEX_B_AUD,
            Codec::Av1 => &[],
        };

        if let Err(err) = stdin
            .write_all(&packet.payload)
            .and_then(|()| stdin.write_all(trailing_aud))
            .and_then(|()| stdin.flush())
        {
            return Err(self.collect_stdin_write_failure(&err, packet.sequence));
        }

        self.pending_packets.push_back(pending);
        self.last_submitted = Some(pending);

        self.drain_ready_frames()
    }

    fn try_recv_decoded(&mut self) -> Result<Vec<DecodedFrame>, MediaError> {
        self.drain_ready_frames()
    }

    fn has_pending_frames(&self) -> bool {
        !self.pending_packets.is_empty()
    }

    fn flush(&mut self) -> Result<Vec<DecodedFrame>, MediaError> {
        if self.finished {
            return Ok(Vec::new());
        }
        self.finished = true;

        // Close stdin so ffmpeg flushes buffered frames and exits cleanly.
        drop(self.stdin.take());

        if let Some(handle) = self.stdout_thread.take() {
            let _ = handle.join();
        }

        let frames = self.drain_ready_frames()?;

        let stderr_text = self
            .stderr_thread
            .take()
            .and_then(|handle| handle.join().ok())
            .unwrap_or_default();

        if let Some(mut child) = self.child.take() {
            let status = child.wait().map_err(|err| MediaError::EncoderProcess {
                message: format!("failed waiting for ffmpeg decoder exit: {err}"),
            })?;
            if !status.success() {
                let detail = compact_ffmpeg_stderr(&stderr_text);
                return Err(MediaError::EncoderProcess {
                    message: if detail.is_empty() {
                        format!(
                            "ffmpeg decoder ({}) exited with status {status}",
                            self.backend
                        )
                    } else {
                        format!(
                            "ffmpeg decoder ({}) exited with status {status}: {detail}",
                            self.backend
                        )
                    },
                });
            }
        }

        Ok(frames)
    }
}

impl Drop for FfmpegH264Decoder {
    fn drop(&mut self) {
        drop(self.stdin.take());
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(handle) = self.stdout_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drain_ready_frames_prunes_stale_pending_packets_after_two_seconds() {
        let (_tx, rx) = mpsc::channel();
        let now = Instant::now();
        let stale_instant = now
            .checked_sub(std::time::Duration::from_secs(3))
            .expect("monotonic clock can subtract 3s");
        let fresh_instant = now;

        let mut decoder = FfmpegH264Decoder {
            backend: DecoderBackendKind::SoftwareH264,
            codec: Codec::H264,
            config: DecoderConfig {
                dimensions: VideoDimensions::new(64, 64).expect("valid dims"),
                output_format: PixelFormat::Bgra8,
                policy: DecoderSelectionPolicy::SoftwareOnly,
            },
            base_instant: stale_instant,
            child: None,
            stdin: None,
            frame_rx: rx,
            stdout_thread: None,
            stderr_thread: None,
            pending_packets: VecDeque::from([
                PendingPacket {
                    sequence: 1,
                    is_keyframe: true,
                    capture_start_us: 0,
                    capture_done_us: 0,
                    encode_start_us: 0,
                    encode_done_us: 0,
                    decode_start_instant: stale_instant,
                },
                PendingPacket {
                    sequence: 2,
                    is_keyframe: false,
                    capture_start_us: 0,
                    capture_done_us: 0,
                    encode_start_us: 0,
                    encode_done_us: 0,
                    decode_start_instant: fresh_instant,
                },
            ]),
            last_submitted: None,
            seen_keyframe: true,
            finished: false,
        };

        let frames = decoder.drain_ready_frames().expect("drain succeeds");
        assert!(frames.is_empty());
        assert_eq!(decoder.pending_packets.len(), 1);
        assert_eq!(decoder.pending_packets[0].sequence, 2);
        assert!(decoder.has_pending_frames());

        // Once the remaining entry is also stale, has_pending_frames() becomes false.
        decoder.pending_packets[0].decode_start_instant = stale_instant;
        let frames2 = decoder.drain_ready_frames().expect("second drain succeeds");
        assert!(frames2.is_empty());
        assert!(!decoder.has_pending_frames());
    }
}
