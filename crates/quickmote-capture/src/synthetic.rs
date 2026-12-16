//! Deterministic synthetic test-pattern frame source for benchmarks and tests.

use std::thread;
use std::time::{Duration, Instant};

use crate::frame::{
    CaptureError, CapturePixelFormat, CaptureSourceInfo, CaptureSourceKind, CapturedFrame,
    FrameSource,
};

/// Configuration for [`SyntheticFrameSource`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntheticSourceConfig {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Target frame rate in frames per second.
    pub fps: u32,
    /// Output pixel format.
    pub pixel_format: CapturePixelFormat,
    /// Optional hard limit on total frames emitted before [`CaptureError::EndOfStream`].
    pub max_frames: Option<u64>,
    /// When `true`, sleeps between frames to pace emission at `fps`.
    pub pace_realtime: bool,
}

impl SyntheticSourceConfig {
    /// Validates dimensions, frame rate, and pixel-format compatibility.
    pub fn validate(&self) -> Result<(), CaptureError> {
        if self.width == 0 || self.height == 0 {
            return Err(CaptureError::InvalidConfig(format!(
                "synthetic frame dimensions must be non-zero, got {}x{}",
                self.width, self.height
            )));
        }
        if self.fps == 0 {
            return Err(CaptureError::InvalidConfig(
                "synthetic frame rate must be greater than zero".into(),
            ));
        }
        if self
            .pixel_format
            .bytes_per_frame(self.width, self.height)
            .is_none()
        {
            return Err(CaptureError::InvalidConfig(format!(
                "dimensions {}x{} are incompatible with pixel format {}",
                self.width, self.height, self.pixel_format
            )));
        }
        Ok(())
    }
}

/// Deterministic in-process test-pattern generator implementing [`FrameSource`].
///
/// Each generated frame contains:
/// - A vertical moving bar whose horizontal offset advances deterministically per frame.
/// - A top-left corner marker alternating between high-contrast bright (even frames)
///   and dark (odd frames) values for visual and automated latency verification.
#[derive(Debug)]
pub struct SyntheticFrameSource {
    config: SyntheticSourceConfig,
    info: CaptureSourceInfo,
    frame_len: usize,
    sequence: u64,
    stopped: bool,
    started_at: Instant,
    pacing_origin: Option<Instant>,
}

impl SyntheticFrameSource {
    /// Creates a new synthetic frame source after validating `config`.
    pub fn new(config: SyntheticSourceConfig) -> Result<Self, CaptureError> {
        config.validate()?;
        let frame_len = config
            .pixel_format
            .bytes_per_frame(config.width, config.height)
            .ok_or_else(|| {
                CaptureError::InvalidConfig("invalid synthetic frame byte size".into())
            })?;

        let info = CaptureSourceInfo {
            kind: CaptureSourceKind::Synthetic,
            width: config.width,
            height: config.height,
            fps: config.fps,
            pixel_format: config.pixel_format,
            display_id: "synthetic-0".into(),
            used_restore_token: false,
            display_picker_shown: false,
        };

        Ok(Self {
            config,
            info,
            frame_len,
            sequence: 0,
            stopped: false,
            started_at: Instant::now(),
            pacing_origin: None,
        })
    }

    fn elapsed_us(&self) -> u64 {
        u64::try_from(self.started_at.elapsed().as_micros()).unwrap_or(u64::MAX)
    }

    fn render_frame(&self, sequence: u64) -> Vec<u8> {
        let width = self.config.width as usize;
        let height = self.config.height as usize;
        let mut data = vec![0u8; self.frame_len];

        match self.config.pixel_format {
            CapturePixelFormat::Bgra8 => fill_packed_frame(&mut data, width, height, 4, sequence),
            CapturePixelFormat::Rgb24 => fill_packed_frame(&mut data, width, height, 3, sequence),
            CapturePixelFormat::Nv12 => fill_nv12_frame(&mut data, width, height, sequence),
        }

        data
    }
}

impl FrameSource for SyntheticFrameSource {
    fn source_info(&self) -> &CaptureSourceInfo {
        &self.info
    }

    fn next_frame(&mut self) -> Result<CapturedFrame, CaptureError> {
        if self.stopped {
            return Err(CaptureError::EndOfStream);
        }
        if let Some(limit) = self.config.max_frames {
            if self.sequence >= limit {
                return Err(CaptureError::EndOfStream);
            }
        }

        if self.config.pace_realtime {
            let origin = *self.pacing_origin.get_or_insert_with(Instant::now);
            if self.sequence > 0 {
                let frame_interval_ns = 1_000_000_000u128 / u128::from(self.config.fps);
                let target_ns = frame_interval_ns.saturating_mul(u128::from(self.sequence));
                let target_offset =
                    Duration::from_nanos(u64::try_from(target_ns).unwrap_or(u64::MAX));
                let deadline = origin + target_offset;
                let now = Instant::now();
                if deadline > now {
                    thread::sleep(deadline - now);
                }
            }
        }

        let capture_start_us = self.elapsed_us();
        let data = self.render_frame(self.sequence);
        let capture_done_us = self.elapsed_us().max(capture_start_us);

        let frame = CapturedFrame {
            sequence: self.sequence,
            width: self.config.width,
            height: self.config.height,
            pixel_format: self.config.pixel_format,
            capture_start_us,
            capture_done_us,
            data,
        };
        self.sequence = self.sequence.saturating_add(1);
        Ok(frame)
    }

    fn stop(&mut self) {
        self.stopped = true;
    }
}

fn bar_range(width: usize, sequence: u64) -> (usize, usize) {
    let bar_width = (width / 8).max(1);
    let step = usize::try_from(sequence % (width as u64)).unwrap_or(0);
    let start = (step.wrapping_mul(7)) % width;
    (start, bar_width)
}

fn in_moving_bar(x: usize, width: usize, bar_start: usize, bar_width: usize) -> bool {
    let dist = (x + width - bar_start) % width;
    dist < bar_width
}

fn fill_packed_frame(data: &mut [u8], width: usize, height: usize, bpp: usize, sequence: u64) {
    let row_bytes = width * bpp;
    let (bar_start, bar_width) = bar_range(width, sequence);
    let mut template_row = vec![0u8; row_bytes];

    for x in 0..width {
        let base = x * bpp;
        let (c0, c1, c2) = if in_moving_bar(x, width, bar_start, bar_width) {
            (220u8, 180u8, 40u8)
        } else {
            let grad = ((x * 255) / width.max(1)) as u8;
            (32u8, grad, 96u8)
        };
        template_row[base] = c0;
        template_row[base + 1] = c1;
        template_row[base + 2] = c2;
        if bpp == 4 {
            template_row[base + 3] = 255;
        }
    }

    for y in 0..height {
        let dst = &mut data[y * row_bytes..(y + 1) * row_bytes];
        dst.copy_from_slice(&template_row);
    }

    // Stamp alternating corner marker in the top-left block.
    let marker_val = if sequence.is_multiple_of(2) {
        255u8
    } else {
        16u8
    };
    let marker_w = width.min(4);
    let marker_h = height.min(4);
    for y in 0..marker_h {
        for x in 0..marker_w {
            let idx = (y * width + x) * bpp;
            data[idx] = marker_val;
            data[idx + 1] = marker_val;
            data[idx + 2] = marker_val;
            if bpp == 4 {
                data[idx + 3] = 255;
            }
        }
    }
}

fn fill_nv12_frame(data: &mut [u8], width: usize, height: usize, sequence: u64) {
    let y_plane_len = width * height;
    let (y_plane, uv_plane) = data.split_at_mut(y_plane_len);
    let (bar_start, bar_width) = bar_range(width, sequence);

    let mut y_row = vec![0u8; width];
    for (x, pixel) in y_row.iter_mut().enumerate() {
        *pixel = if in_moving_bar(x, width, bar_start, bar_width) {
            210u8
        } else {
            let grad = ((x * 160) / width.max(1)) as u8;
            40u8.saturating_add(grad)
        };
    }

    for row in y_plane.chunks_exact_mut(width) {
        row.copy_from_slice(&y_row);
    }

    // Alternating top-left corner marker in the luma plane.
    let marker_luma = if sequence.is_multiple_of(2) {
        235u8
    } else {
        16u8
    };
    let marker_w = width.min(4);
    let marker_h = height.min(4);
    for y in 0..marker_h {
        for x in 0..marker_w {
            y_plane[y * width + x] = marker_luma;
        }
    }

    // Interleaved UV chroma plane with a subtle deterministic tint inside the moving bar.
    let mut uv_row = vec![128u8; width];
    for pair in 0..(width / 2) {
        let x = pair * 2;
        if in_moving_bar(x, width, bar_start, bar_width) {
            uv_row[x] = 96;
            uv_row[x + 1] = 176;
        }
    }
    for row in uv_plane.chunks_exact_mut(width) {
        row.copy_from_slice(&uv_row);
    }
}
