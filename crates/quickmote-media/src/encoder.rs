//! Video encoder trait, FFmpeg hardware/software H.264 adapter, and deterministic fake encoder.

use std::collections::VecDeque;
use std::fmt;
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::h264::{contains_keyframe, AnnexBAccessUnitSplitter};
use crate::negotiate::HostEncoderCapabilities;
use crate::types::{
    Codec, EncodedPacket, EncoderBackendKind, EncoderConfig, FrameTimestamps, MediaError,
    PixelFormat, RawFrame, VideoDimensions,
};

/// Default Linux VA-API DRM render node path used when [`EncoderConfig::vaapi_device`] is `None`.
const DEFAULT_VAAPI_DEVICE: &str = "/dev/dri/renderD128";

/// Video encoder interface accepting uncompressed [`RawFrame`] inputs and emitting encoded
/// [`EncodedPacket`] access units.
pub trait VideoEncoder {
    /// Returns the active encoder backend kind.
    fn backend(&self) -> EncoderBackendKind;

    /// Returns the video codec produced by this encoder.
    fn codec(&self) -> Codec;

    /// Submits a raw frame for encoding and returns any encoded packets ready immediately.
    ///
    /// # Errors
    ///
    /// Returns an error if the frame does not match the encoder configuration or the underlying
    /// encoder fails.
    fn encode(&mut self, frame: &RawFrame) -> Result<Vec<EncodedPacket>, MediaError>;

    /// Flushes any buffered frames from the encoder and returns all remaining encoded packets.
    ///
    /// # Errors
    ///
    /// Returns an error if the encoder fails while flushing or shutting down.
    fn finish(&mut self) -> Result<Vec<EncodedPacket>, MediaError>;

    /// Requests that the encoder emit an IDR keyframe with inline parameter sets on the next
    /// [`encode`](Self::encode) call.
    ///
    /// # Errors
    ///
    /// Returns [`MediaError`] if the underlying encoder fails to reset or schedule a keyframe.
    fn request_keyframe(&mut self) -> Result<(), MediaError> {
        Ok(())
    }

    /// Updates the encoder's target average bitrate in kilobits per second at runtime when
    /// supported by the active backend.
    ///
    /// Backends that do not support live bitrate reconfiguration without restarting treat this as
    /// a no-op after validating non-zero input.
    ///
    /// # Errors
    ///
    /// Returns [`MediaError::InvalidConfig`] when `bitrate_kbps == 0`, or backend-specific
    /// [`MediaError`] if reconfiguration fails.
    fn set_bitrate_kbps(&mut self, bitrate_kbps: u32) -> Result<(), MediaError> {
        if bitrate_kbps == 0 {
            return Err(MediaError::InvalidConfig {
                reason: "bitrate_kbps must be greater than zero".to_string(),
            });
        }
        Ok(())
    }
}

/// Validates that an incoming [`RawFrame`] matches the configured dimensions and pixel format.
fn validate_frame_against_config(
    frame: &RawFrame,
    config: &EncoderConfig,
) -> Result<(), MediaError> {
    if frame.dimensions != config.dimensions {
        return Err(MediaError::InvalidDimensions {
            width: frame.dimensions.width,
            height: frame.dimensions.height,
            reason: format!(
                "frame dimensions {}x{} do not match encoder dimensions {}x{}",
                frame.dimensions.width,
                frame.dimensions.height,
                config.dimensions.width,
                config.dimensions.height
            ),
        });
    }
    if frame.pixel_format != config.input_format {
        return Err(MediaError::InvalidConfig {
            reason: format!(
                "frame pixel format `{}` does not match encoder input format `{}`",
                frame.pixel_format.ffmpeg_pix_fmt(),
                config.input_format.ffmpeg_pix_fmt()
            ),
        });
    }
    let expected = config
        .input_format
        .bytes_per_frame(config.dimensions.width, config.dimensions.height)
        .ok_or_else(|| MediaError::InvalidConfig {
            reason: "configured frame dimensions are incompatible with input pixel format"
                .to_string(),
        })?;
    if frame.data.len() != expected {
        return Err(MediaError::FrameSizeMismatch {
            expected,
            actual: frame.data.len(),
        });
    }
    Ok(())
}

/// Deterministic in-memory H.264 encoder emitting valid synthetic Annex-B payloads for fast
/// pipeline testing without spawning external processes.
#[derive(Debug, Clone)]
pub struct FakeVideoEncoder {
    config: EncoderConfig,
    frames_encoded: u64,
    simulated_encode_us: u64,
    force_next_keyframe: bool,
}

impl FakeVideoEncoder {
    /// Creates a new [`FakeVideoEncoder`] after validating `config`.
    ///
    /// # Errors
    ///
    /// Returns [`MediaError`] if `config.validate()` fails.
    pub fn new(config: EncoderConfig) -> Result<Self, MediaError> {
        config.validate()?;
        Ok(Self {
            config,
            frames_encoded: 0,
            simulated_encode_us: 1_000,
            force_next_keyframe: false,
        })
    }

    /// Sets the deterministic simulated encode latency in microseconds added to each emitted
    /// packet's timestamps.
    #[must_use]
    pub const fn with_simulated_encode_us(mut self, simulated_encode_us: u64) -> Self {
        self.simulated_encode_us = simulated_encode_us;
        self
    }
}

impl VideoEncoder for FakeVideoEncoder {
    fn backend(&self) -> EncoderBackendKind {
        EncoderBackendKind::Fake
    }

    fn codec(&self) -> Codec {
        Codec::H264
    }

    fn encode(&mut self, frame: &RawFrame) -> Result<Vec<EncodedPacket>, MediaError> {
        validate_frame_against_config(frame, &self.config)?;

        let interval = u64::from(self.config.keyframe_interval);
        let is_keyframe = self.force_next_keyframe || self.frames_encoded.is_multiple_of(interval);
        self.force_next_keyframe = false;
        self.frames_encoded = self.frames_encoded.saturating_add(1);

        let seq_bytes = frame.sequence.to_be_bytes();
        let mut payload = Vec::with_capacity(if is_keyframe { 36 } else { 16 });
        if is_keyframe {
            // Synthetic SPS (type 7) + PPS (type 8) + IDR slice (type 5)
            payload.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xC0, 0x1F]);
            payload.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, 0x80]);
            payload.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84]);
        } else {
            // Synthetic Non-IDR P-frame slice (type 1)
            payload.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x41, 0x9A, 0x24]);
        }
        payload.extend_from_slice(&seq_bytes);

        let encode_start_us = frame.timestamps.capture_done_us;
        let encode_done_us = encode_start_us.saturating_add(self.simulated_encode_us);

        Ok(vec![EncodedPacket {
            sequence: frame.sequence,
            codec: Codec::H264,
            backend: EncoderBackendKind::Fake,
            is_keyframe,
            capture_start_us: frame.timestamps.capture_start_us,
            capture_done_us: frame.timestamps.capture_done_us,
            encode_start_us,
            encode_done_us,
            payload,
        }])
    }

    fn finish(&mut self) -> Result<Vec<EncodedPacket>, MediaError> {
        Ok(Vec::new())
    }

    fn request_keyframe(&mut self) -> Result<(), MediaError> {
        self.force_next_keyframe = true;
        Ok(())
    }

    fn set_bitrate_kbps(&mut self, bitrate_kbps: u32) -> Result<(), MediaError> {
        if bitrate_kbps == 0 {
            return Err(MediaError::InvalidConfig {
                reason: "bitrate_kbps must be greater than zero".to_string(),
            });
        }
        self.config.bitrate_kbps = bitrate_kbps;
        Ok(())
    }
}

/// Builds the FFmpeg CLI argument list for piping raw frames on stdin (`pipe:0`) and receiving
/// Annex-B H.264 bytes on stdout (`pipe:1`).
///
/// # Errors
///
/// Returns [`MediaError::InvalidDimensions`] or [`MediaError::InvalidConfig`] if `config` fails
/// validation, or [`MediaError::UnsupportedBackend`] if `backend` is [`EncoderBackendKind::Fake`].
pub fn build_ffmpeg_args(
    backend: EncoderBackendKind,
    config: &EncoderConfig,
) -> Result<Vec<String>, MediaError> {
    config.validate()?;

    if backend == EncoderBackendKind::Fake {
        return Err(MediaError::UnsupportedBackend {
            backend,
            reason: "fake encoder does not spawn ffmpeg".to_string(),
        });
    }

    let mut args = vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
    ];

    if backend == EncoderBackendKind::VaApi {
        let device = config
            .vaapi_device
            .as_deref()
            .unwrap_or(DEFAULT_VAAPI_DEVICE);
        args.push("-vaapi_device".to_string());
        args.push(device.to_string());
    }

    // Note: Do not pass `-fflags +nobuffer` before `-f rawvideo`; FFmpeg's stream probe reads
    // and discards frame 0 when `AVFMT_FLAG_NOBUFFER` is set on rawvideo input.
    args.extend([
        "-f".to_string(),
        "rawvideo".to_string(),
        "-pix_fmt".to_string(),
        config.input_format.ffmpeg_pix_fmt().to_string(),
        "-s".to_string(),
        format!("{}x{}", config.dimensions.width, config.dimensions.height),
        "-r".to_string(),
        config.fps.to_string(),
        "-i".to_string(),
        "pipe:0".to_string(),
    ]);

    match backend {
        EncoderBackendKind::VaApi => {
            args.extend([
                "-vf".to_string(),
                "format=nv12,hwupload".to_string(),
                "-c:v".to_string(),
                "h264_vaapi".to_string(),
                "-bf".to_string(),
                "0".to_string(),
            ]);
        }
        EncoderBackendKind::Nvenc => {
            let bufsize_kbps = (config.bitrate_kbps / 4).max(500);
            args.extend([
                "-c:v".to_string(),
                "h264_nvenc".to_string(),
                "-preset".to_string(),
                "p3".to_string(),
                "-tune".to_string(),
                "ull".to_string(),
                "-zerolatency".to_string(),
                "1".to_string(),
                "-delay".to_string(),
                "0".to_string(),
                "-bf".to_string(),
                "0".to_string(),
                "-no-scenecut".to_string(),
                "1".to_string(),
                "-forced-idr".to_string(),
                "1".to_string(),
                "-repeat-headers".to_string(),
                "1".to_string(),
                "-rc".to_string(),
                "vbr".to_string(),
                "-cq".to_string(),
                "23".to_string(),
                "-maxrate".to_string(),
                format!("{}k", config.bitrate_kbps),
                "-bufsize".to_string(),
                format!("{bufsize_kbps}k"),
                "-pix_fmt".to_string(),
                "nv12".to_string(),
            ]);
        }
        EncoderBackendKind::VideoToolbox => {
            args.extend([
                "-c:v".to_string(),
                "h264_videotoolbox".to_string(),
                "-realtime".to_string(),
                "true".to_string(),
                "-allow_sw".to_string(),
                "1".to_string(),
                "-bf".to_string(),
                "0".to_string(),
                "-pix_fmt".to_string(),
                "nv12".to_string(),
            ]);
        }
        EncoderBackendKind::SoftwareX264 => {
            args.extend([
                "-c:v".to_string(),
                "libx264".to_string(),
                "-preset".to_string(),
                "ultrafast".to_string(),
                "-tune".to_string(),
                "zerolatency".to_string(),
                "-bf".to_string(),
                "0".to_string(),
                "-x264-params".to_string(),
                "repeat-headers=1:annexb=1".to_string(),
                "-pix_fmt".to_string(),
                "yuv420p".to_string(),
            ]);
        }
        EncoderBackendKind::Fake => unreachable!(),
    }

    args.extend([
        "-g".to_string(),
        config.keyframe_interval.to_string(),
        "-b:v".to_string(),
        format!("{}k", config.bitrate_kbps),
        "-flush_packets".to_string(),
        "1".to_string(),
        "-f".to_string(),
        "h264".to_string(),
        "pipe:1".to_string(),
    ]);

    Ok(args)
}

/// Parses the stdout of `ffmpeg -hide_banner -encoders` into deduplicated
/// [`HostEncoderCapabilities`] ordered by hardware preference (`VaApi`, `Nvenc`, `VideoToolbox`,
/// `SoftwareX264`) and codec order (`H264`, `Hevc`, `Av1`).
#[must_use]
pub fn parse_ffmpeg_encoders_output(output: &str) -> HostEncoderCapabilities {
    let mut has_vaapi = false;
    let mut has_nvenc = false;
    let mut has_videotoolbox = false;
    let mut has_x264 = false;
    let mut has_h264 = false;
    let mut has_hevc = false;
    let mut has_av1 = false;

    for line in output.lines() {
        let trimmed = line.trim_start();
        let mut parts = trimmed.split_whitespace();
        let Some(flags) = parts.next() else {
            continue;
        };
        if flags.len() != 6 || !flags.starts_with('V') {
            continue;
        }
        let Some(name) = parts.next() else {
            continue;
        };

        match name {
            "h264_vaapi" => {
                has_vaapi = true;
                has_h264 = true;
            }
            "h264_nvenc" => {
                has_nvenc = true;
                has_h264 = true;
            }
            "h264_videotoolbox" => {
                has_videotoolbox = true;
                has_h264 = true;
            }
            "libx264" => {
                has_x264 = true;
                has_h264 = true;
            }
            "libx265" | "hevc_vaapi" | "hevc_nvenc" | "hevc_videotoolbox" => {
                has_hevc = true;
            }
            "libsvtav1" | "libaom-av1" | "av1_vaapi" | "av1_nvenc" | "av1_videotoolbox" => {
                has_av1 = true;
            }
            _ => {}
        }
    }

    let mut available_backends = Vec::new();
    if has_vaapi {
        available_backends.push(EncoderBackendKind::VaApi);
    }
    if has_nvenc {
        available_backends.push(EncoderBackendKind::Nvenc);
    }
    if has_videotoolbox {
        available_backends.push(EncoderBackendKind::VideoToolbox);
    }
    if has_x264 {
        available_backends.push(EncoderBackendKind::SoftwareX264);
    }

    let mut supported_codecs = Vec::new();
    if has_h264 {
        supported_codecs.push(Codec::H264);
    }
    if has_hevc {
        supported_codecs.push(Codec::Hevc);
    }
    if has_av1 {
        supported_codecs.push(Codec::Av1);
    }

    HostEncoderCapabilities {
        available_backends,
        supported_codecs,
    }
}

/// Probes the local `ffmpeg` binary (`ffmpeg -hide_banner -encoders`) to discover available
/// hardware and software encoder backends.
///
/// Returns empty [`HostEncoderCapabilities`] if `ffmpeg` is not installed or exits unsuccessfully.
#[must_use]
pub fn probe_ffmpeg_encoders() -> HostEncoderCapabilities {
    let Ok(output) = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
    else {
        return HostEncoderCapabilities::default();
    };
    if !output.status.success() {
        return HostEncoderCapabilities::default();
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_ffmpeg_encoders_output(&stdout)
}

/// Runs a lightweight single-frame H.264 encode probe through `ffmpeg` to verify that `backend`
/// can initialize and emit Annex-B output at runtime on the current host.
///
/// This distinguishes encoders compiled into `ffmpeg` (such as `h264_vaapi` on stock Linux
/// packages) from backends whose GPU drivers and render nodes are actually usable at runtime.
///
/// # Errors
///
/// Returns [`MediaError`] if `backend` is [`EncoderBackendKind::Fake`], if `ffmpeg` cannot
/// initialize the backend, or if no encoded Annex-B output is produced.
pub fn probe_ffmpeg_backend_usable(
    backend: EncoderBackendKind,
    config: &EncoderConfig,
) -> Result<(), MediaError> {
    if backend == EncoderBackendKind::Fake {
        return Err(MediaError::UnsupportedBackend {
            backend,
            reason: "fake encoder does not use ffmpeg".to_string(),
        });
    }

    let dimensions = VideoDimensions::new(320, 180)?;
    let probe_config = EncoderConfig {
        dimensions,
        fps: 30,
        bitrate_kbps: 800,
        keyframe_interval: 30,
        input_format: PixelFormat::Bgra8,
        vaapi_device: config.vaapi_device.clone(),
    };
    let byte_len = PixelFormat::Bgra8
        .bytes_per_frame(dimensions.width, dimensions.height)
        .ok_or_else(|| MediaError::InvalidConfig {
            reason: "failed computing probe frame size".to_string(),
        })?;
    let frame = RawFrame::new(
        0,
        dimensions,
        PixelFormat::Bgra8,
        FrameTimestamps {
            capture_start_us: 0,
            capture_done_us: 0,
        },
        vec![0u8; byte_len],
    )?;

    let mut encoder = FfmpegH264Encoder::new(backend, probe_config)?;
    let mut packets = encoder.encode(&frame)?;
    packets.extend(encoder.finish()?);

    if packets.iter().all(|pkt| pkt.payload.is_empty()) {
        return Err(MediaError::EncoderProcess {
            message: format!("ffmpeg ({backend}) probe produced no H.264 output"),
        });
    }

    Ok(())
}

#[derive(Debug, Clone, Copy)]
struct PendingFrame {
    sequence: u64,
    capture_start_us: u64,
    capture_done_us: u64,
    encode_start_instant: Instant,
}

const ENCODE_FIRST_CHUNK_WAIT: Duration = Duration::from_millis(16);
const AU_IDLE_FLUSH_WAIT: Duration = Duration::from_millis(2);

struct RawStdoutChunk {
    bytes: Vec<u8>,
    received_at: Instant,
}

/// Hardware or software H.264 encoder backed by a streaming `ffmpeg` child process.
///
/// Raw frames are written to `ffmpeg`'s stdin pipe while a dedicated background reader thread
/// streams stdout chunks into [`AnnexBAccessUnitSplitter`]. Low-latency idle Access-Unit flushing
/// emits completed single-slice frames within ~2 ms of encoder output instead of stalling until
/// the next frame's start code arrives.
pub struct FfmpegH264Encoder {
    backend: EncoderBackendKind,
    config: EncoderConfig,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    chunk_rx: Receiver<Result<RawStdoutChunk, String>>,
    splitter: AnnexBAccessUnitSplitter,
    last_chunk_instant: Option<Instant>,
    stdout_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<String>>,
    pending_frames: VecDeque<PendingFrame>,
    last_submitted: Option<PendingFrame>,
    finished: bool,
}

impl fmt::Debug for FfmpegH264Encoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FfmpegH264Encoder")
            .field("backend", &self.backend)
            .field("config", &self.config)
            .field("pending_frames", &self.pending_frames.len())
            .field("finished", &self.finished)
            .finish()
    }
}

impl FfmpegH264Encoder {
    /// Spawns an `ffmpeg` subprocess configured for `backend` and `config`.
    ///
    /// # Errors
    ///
    /// Returns [`MediaError::UnsupportedBackend`], [`MediaError::InvalidDimensions`], or
    /// [`MediaError::InvalidConfig`] if arguments cannot be constructed, or
    /// [`MediaError::EncoderProcess`] if spawning `ffmpeg` fails.
    pub fn new(backend: EncoderBackendKind, config: EncoderConfig) -> Result<Self, MediaError> {
        let args = build_ffmpeg_args(backend, &config)?;

        let mut child = Command::new("ffmpeg")
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| MediaError::EncoderProcess {
                message: format!("failed to spawn ffmpeg ({backend}): {err}"),
            })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| MediaError::EncoderProcess {
                message: "failed to acquire ffmpeg stdin pipe".to_string(),
            })?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| MediaError::EncoderProcess {
                message: "failed to acquire ffmpeg stdout pipe".to_string(),
            })?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| MediaError::EncoderProcess {
                message: "failed to acquire ffmpeg stderr pipe".to_string(),
            })?;

        let (chunk_tx, chunk_rx) = mpsc::channel();
        let stdout_thread = thread::spawn(move || {
            let mut buf = [0u8; 65_536];
            loop {
                match stdout.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let received_at = Instant::now();
                        if chunk_tx
                            .send(Ok(RawStdoutChunk {
                                bytes: buf[..n].to_vec(),
                                received_at,
                            }))
                            .is_err()
                        {
                            return;
                        }
                    }
                    Err(err) => {
                        let _ = chunk_tx.send(Err(err.to_string()));
                        break;
                    }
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
            config,
            child: Some(child),
            stdin: Some(stdin),
            chunk_rx,
            splitter: AnnexBAccessUnitSplitter::new(),
            last_chunk_instant: None,
            stdout_thread: Some(stdout_thread),
            stderr_thread: Some(stderr_thread),
            pending_frames: VecDeque::new(),
            last_submitted: None,
            finished: false,
        })
    }

    fn ingest_chunk(&mut self, chunk: RawStdoutChunk, packets: &mut Vec<EncodedPacket>) {
        self.last_chunk_instant = Some(chunk.received_at);
        for au in self.splitter.push(&chunk.bytes) {
            packets.push(self.build_packet(au, chunk.received_at));
        }
    }

    fn drain_ready_packets(
        &mut self,
        wait_for_frame: bool,
    ) -> Result<Vec<EncodedPacket>, MediaError> {
        let mut packets = Vec::new();

        // First ingest any stdout chunks already buffered in the channel.
        loop {
            match self.chunk_rx.try_recv() {
                Ok(Ok(chunk)) => self.ingest_chunk(chunk, &mut packets),
                Ok(Err(err)) => {
                    return Err(MediaError::Io {
                        message: format!("failed reading ffmpeg stdout: {err}"),
                    });
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }

        if !wait_for_frame {
            return Ok(packets);
        }

        let wait_deadline = Instant::now() + ENCODE_FIRST_CHUNK_WAIT;
        while packets.is_empty() {
            let timeout = if self.splitter.has_pending_vcl_frame() {
                AU_IDLE_FLUSH_WAIT
            } else {
                let remaining = wait_deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                remaining
            };

            match self.chunk_rx.recv_timeout(timeout) {
                Ok(Ok(chunk)) => self.ingest_chunk(chunk, &mut packets),
                Ok(Err(err)) => {
                    return Err(MediaError::Io {
                        message: format!("failed reading ffmpeg stdout: {err}"),
                    });
                }
                Err(RecvTimeoutError::Timeout) => {
                    if let Some(au) = self.splitter.flush_idle_access_unit() {
                        let done = self.last_chunk_instant.unwrap_or_else(Instant::now);
                        packets.push(self.build_packet(au, done));
                    }
                    break;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }

        // Drain any remaining chunks that arrived immediately after the first packet.
        loop {
            match self.chunk_rx.try_recv() {
                Ok(Ok(chunk)) => self.ingest_chunk(chunk, &mut packets),
                Ok(Err(err)) => {
                    return Err(MediaError::Io {
                        message: format!("failed reading ffmpeg stdout: {err}"),
                    });
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }

        Ok(packets)
    }

    fn build_packet(&mut self, payload: Vec<u8>, done_instant: Instant) -> EncodedPacket {
        let meta = self
            .pending_frames
            .pop_front()
            .or(self.last_submitted)
            .unwrap_or(PendingFrame {
                sequence: 0,
                capture_start_us: 0,
                capture_done_us: 0,
                encode_start_instant: done_instant,
            });

        let measured_encode_us = u64::try_from(
            done_instant
                .saturating_duration_since(meta.encode_start_instant)
                .as_micros(),
        )
        .unwrap_or(u64::MAX);
        let encode_start_us = meta.capture_done_us;
        let encode_done_us = encode_start_us.saturating_add(measured_encode_us);
        let is_keyframe = contains_keyframe(&payload);

        EncodedPacket {
            sequence: meta.sequence,
            codec: Codec::H264,
            backend: self.backend,
            is_keyframe,
            capture_start_us: meta.capture_start_us,
            capture_done_us: meta.capture_done_us,
            encode_start_us,
            encode_done_us,
            payload,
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
                            "ffmpeg ({}) failed ({exit_status}) while writing frame {sequence}: {write_err}",
                            self.backend
                        )
                    } else {
                        format!("ffmpeg ({}) failed ({exit_status}): {detail}", self.backend)
                    },
                };
            }
        }

        if !detail.is_empty() {
            return MediaError::EncoderProcess {
                message: format!(
                    "ffmpeg ({}) failed on frame {sequence}: {detail}",
                    self.backend
                ),
            };
        }

        MediaError::Io {
            message: format!("failed writing frame {sequence} to ffmpeg stdin: {write_err}"),
        }
    }

    fn shutdown_process(&mut self) {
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

fn compact_ffmpeg_stderr(stderr_text: &str) -> String {
    stderr_text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" | ")
}

impl VideoEncoder for FfmpegH264Encoder {
    fn backend(&self) -> EncoderBackendKind {
        self.backend
    }

    fn codec(&self) -> Codec {
        Codec::H264
    }

    fn encode(&mut self, frame: &RawFrame) -> Result<Vec<EncodedPacket>, MediaError> {
        if self.finished {
            return Err(MediaError::EncoderProcess {
                message: "cannot encode after finish() has been called".to_string(),
            });
        }
        validate_frame_against_config(frame, &self.config)?;

        let pending = PendingFrame {
            sequence: frame.sequence,
            capture_start_us: frame.timestamps.capture_start_us,
            capture_done_us: frame.timestamps.capture_done_us,
            encode_start_instant: Instant::now(),
        };

        let Some(stdin) = self.stdin.as_mut() else {
            return Err(MediaError::EncoderProcess {
                message: "ffmpeg stdin pipe is closed".to_string(),
            });
        };

        if let Err(err) = stdin.write_all(&frame.data).and_then(|()| stdin.flush()) {
            return Err(self.collect_stdin_write_failure(&err, frame.sequence));
        }

        self.pending_frames.push_back(pending);
        self.last_submitted = Some(pending);

        self.drain_ready_packets(true)
    }

    fn finish(&mut self) -> Result<Vec<EncodedPacket>, MediaError> {
        if self.finished {
            return Ok(Vec::new());
        }
        self.finished = true;

        // Close stdin so ffmpeg flushes buffered frames and exits cleanly.
        drop(self.stdin.take());

        if let Some(handle) = self.stdout_thread.take() {
            let _ = handle.join();
        }

        let mut packets = self.drain_ready_packets(false)?;
        if let Some(final_au) = self.splitter.flush() {
            let done = self.last_chunk_instant.unwrap_or_else(Instant::now);
            packets.push(self.build_packet(final_au, done));
        }

        let stderr_text = self
            .stderr_thread
            .take()
            .and_then(|handle| handle.join().ok())
            .unwrap_or_default();

        if let Some(mut child) = self.child.take() {
            let status = child.wait().map_err(|err| MediaError::EncoderProcess {
                message: format!("failed waiting for ffmpeg exit: {err}"),
            })?;
            if !status.success() {
                let detail = stderr_text.trim();
                return Err(MediaError::EncoderProcess {
                    message: if detail.is_empty() {
                        format!("ffmpeg ({}) exited with status {status}", self.backend)
                    } else {
                        format!(
                            "ffmpeg ({}) exited with status {status}: {detail}",
                            self.backend
                        )
                    },
                });
            }
        }

        Ok(packets)
    }

    fn request_keyframe(&mut self) -> Result<(), MediaError> {
        if self.finished {
            return Ok(());
        }
        self.shutdown_process();
        self.pending_frames.clear();
        self.last_submitted = None;
        self.last_chunk_instant = None;
        self.splitter = AnnexBAccessUnitSplitter::new();

        let fresh = Self::new(self.backend, self.config.clone())?;
        *self = fresh;
        Ok(())
    }
}

impl Drop for FfmpegH264Encoder {
    fn drop(&mut self) {
        self.shutdown_process();
    }
}
