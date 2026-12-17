//! Objective image quality, text sharpness, edge-retention, and frame motion assessment.
//!
//! All quality metrics operate on Rec.709 luma extracted from uncompressed [`PixelFormat::Bgra8`],
//! [`PixelFormat::Rgb24`], or [`PixelFormat::Nv12`] frames using pure standard-library Rust.

use crate::types::{FrameTimestamps, MediaError, PixelFormat, RawFrame, VideoDimensions};

/// Crisp 5x7 1-pixel-stroke bitmap glyphs representing representative terminal and editor text.
/// Each entry encodes 7 rows; the lower 5 bits of each byte (`0b10000`..`0b00001`) are columns.
const BITMAP_GLYPHS: &[[u8; 7]] = &[
    // 'Q'
    [
        0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101,
    ],
    // 'M'
    [
        0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001,
    ],
    // 'T'
    [
        0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
    ],
    // 'E'
    [
        0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
    ],
    // 'R'
    [
        0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
    ],
    // 'H'
    [
        0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
    ],
    // '0'
    [
        0b01110, 0b10011, 0b10101, 0b10101, 0b11001, 0b10001, 0b01110,
    ],
    // '8'
    [
        0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
    ],
    // '['
    [
        0b01110, 0b01000, 0b01000, 0b01000, 0b01000, 0b01000, 0b01110,
    ],
    // ']'
    [
        0b01110, 0b00010, 0b00010, 0b00010, 0b00010, 0b00010, 0b01110,
    ],
    // ':'
    [
        0b00000, 0b00100, 0b00100, 0b00000, 0b00100, 0b00100, 0b00000,
    ],
    // '/'
    [
        0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000,
    ],
];

struct BgraCanvas<'a> {
    buf: &'a mut [u8],
    width: usize,
    height: usize,
}

#[derive(Clone, Copy)]
struct Rect {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
}

impl<'a> BgraCanvas<'a> {
    fn new(buf: &'a mut [u8], width: usize, height: usize) -> Self {
        Self { buf, width, height }
    }

    fn set_pixel(&mut self, x: usize, y: usize, bgra: [u8; 4]) {
        if x < self.width && y < self.height {
            let idx = (y * self.width + x) * 4;
            self.buf[idx..idx + 4].copy_from_slice(&bgra);
        }
    }

    fn fill_rect(&mut self, rect: Rect, bgra: [u8; 4]) {
        let x_end = rect.x1.min(self.width);
        let y_end = rect.y1.min(self.height);
        for y in rect.y0.min(self.height)..y_end {
            for x in rect.x0.min(self.width)..x_end {
                self.set_pixel(x, y, bgra);
            }
        }
    }

    fn draw_glyph_rows(&mut self, rect: Rect, fg: [u8; 4], seed: usize) {
        let cell_w = 7usize;
        let cell_h = 10usize;
        if rect.x1 <= rect.x0 + 5 || rect.y1 <= rect.y0 + 7 {
            return;
        }

        let mut row_idx = 0usize;
        let mut y = rect.y0;
        while y + 7 <= rect.y1 {
            let mut col_idx = 0usize;
            let mut x = rect.x0;
            while x + 5 <= rect.x1 {
                // Insert periodic word spacing to mirror real source code / terminal output.
                if col_idx % 7 != 6 {
                    let glyph =
                        &BITMAP_GLYPHS[(seed + row_idx * 5 + col_idx) % BITMAP_GLYPHS.len()];
                    for (gy, &row_bits) in glyph.iter().enumerate() {
                        for gx in 0..5usize {
                            if (row_bits >> (4 - gx)) & 1 == 1 {
                                self.set_pixel(x + gx, y + gy, fg);
                            }
                        }
                    }
                }
                x += cell_w;
                col_idx += 1;
            }
            y += cell_h;
            row_idx += 1;
        }
    }
}

/// Generates a deterministic desktop/UI [`RawFrame`] (`PixelFormat::Bgra8`) designed to exercise
/// objective text sharpness, hairline UI rendering, and motion-vs-static detection.
///
/// The generated frame contains:
/// - A light-mode code-editor region with high-contrast dark-on-light 1px bitmap glyphs,
/// - A dark-mode terminal region with high-contrast light-on-dark 1px bitmap glyphs,
/// - 1px horizontal/vertical hairline UI borders and a 1px high-frequency checkerboard sub-region,
/// - A high-contrast moving motion bar shifted by `motion_offset` (keeping `motion_offset == 0`
///   across frames simulates a static desktop; incrementing it simulates rapid motion).
///
/// # Errors
///
/// Returns [`MediaError::InvalidDimensions`] when `width` or `height` is zero or overflows frame
/// size arithmetic.
pub fn generate_text_sharpness_test_frame(
    width: u32,
    height: u32,
    sequence: u64,
    motion_offset: u32,
) -> Result<RawFrame, MediaError> {
    let dimensions = VideoDimensions::new(width, height)?;
    let byte_len = PixelFormat::Bgra8
        .bytes_per_frame(width, height)
        .ok_or_else(|| MediaError::InvalidDimensions {
            width,
            height,
            reason: "dimensions overflow BGRA8 frame size".to_string(),
        })?;

    let w = usize::try_from(width).map_err(|_| MediaError::InvalidDimensions {
        width,
        height,
        reason: "width exceeds platform pointer size".to_string(),
    })?;
    let h = usize::try_from(height).map_err(|_| MediaError::InvalidDimensions {
        width,
        height,
        reason: "height exceeds platform pointer size".to_string(),
    })?;

    let mut data = vec![0u8; byte_len];
    {
        let mut canvas = BgraCanvas::new(&mut data, w, h);

        // Colors in BGRA byte order.
        let light_bg = [244u8, 244, 246, 255];
        let dark_text = [16u8, 18, 22, 255];
        let dark_bg = [18u8, 20, 24, 255];
        let light_text = [238u8, 242, 246, 255];
        let hairline_dark = [32u8, 36, 44, 255];
        let hairline_light = [220u8, 224, 230, 255];
        let motion_track = [28u8, 32, 38, 255];
        let motion_bar = [250u8, 250, 250, 255];
        let motion_accent = [235u8, 170, 30, 255];

        let motion_h = (h / 5).max(1).min(h);
        let content_h = h.saturating_sub(motion_h);
        let split_y = content_h / 2;

        // Top half: light-background editor with dark text.
        canvas.fill_rect(
            Rect {
                x0: 0,
                y0: 0,
                x1: w,
                y1: split_y,
            },
            light_bg,
        );
        // Bottom content half: dark-background terminal with bright text.
        canvas.fill_rect(
            Rect {
                x0: 0,
                y0: split_y,
                x1: w,
                y1: content_h,
            },
            dark_bg,
        );
        // Motion lane at bottom.
        canvas.fill_rect(
            Rect {
                x0: 0,
                y0: content_h,
                x1: w,
                y1: h,
            },
            motion_track,
        );

        // 1px outer border and horizontal/vertical UI hairline dividers.
        for x in 0..w {
            canvas.set_pixel(x, 0, hairline_dark);
            if split_y < h {
                canvas.set_pixel(x, split_y, hairline_dark);
            }
            if content_h > 0 && content_h < h {
                canvas.set_pixel(x, content_h, hairline_light);
            }
        }
        let split_x = (w * 3) / 4;
        for y in 0..content_h {
            canvas.set_pixel(0, y, hairline_dark);
            canvas.set_pixel(w.saturating_sub(1), y, hairline_dark);
            if split_x < w {
                let line_color = if y < split_y {
                    hairline_dark
                } else {
                    hairline_light
                };
                canvas.set_pixel(split_x, y, line_color);
            }
        }

        // Crisp 1px bitmap glyphs in dark-on-light and light-on-dark panels.
        let text_right = split_x.saturating_sub(3);
        canvas.draw_glyph_rows(
            Rect {
                x0: 4,
                y0: 3,
                x1: text_right,
                y1: split_y.saturating_sub(2),
            },
            dark_text,
            0,
        );
        canvas.draw_glyph_rows(
            Rect {
                x0: 4,
                y0: split_y.saturating_add(3),
                x1: text_right,
                y1: content_h.saturating_sub(2),
            },
            light_text,
            3,
        );

        // Right sidebar: 1px checkerboard sub-region and fine horizontal/vertical hairlines.
        let checker_x0 = split_x.saturating_add(3);
        let checker_x1 = w.saturating_sub(3);
        if checker_x1 > checker_x0 && split_y > 6 {
            for y in 3..split_y.saturating_sub(3) {
                for x in checker_x0..checker_x1 {
                    let color = if (x + y) % 2 == 0 {
                        dark_text
                    } else {
                        light_bg
                    };
                    canvas.set_pixel(x, y, color);
                }
            }
        }
        if checker_x1 > checker_x0 && content_h > split_y.saturating_add(6) {
            for y in split_y.saturating_add(3)..content_h.saturating_sub(3) {
                for x in checker_x0..checker_x1 {
                    let is_hairline = (y % 4 == 0) || (x % 6 == 0);
                    let color = if is_hairline { light_text } else { dark_bg };
                    canvas.set_pixel(x, y, color);
                }
            }
        }

        // Moving high-contrast motion bar in bottom lane (wraps cleanly across width).
        let bar_w = (w / 5).max(1).min(w);
        let shift = usize::try_from(motion_offset).unwrap_or(0) % w;
        let bar_y0 = content_h.saturating_add(usize::from(motion_h > 3));
        let bar_y1 = h
            .saturating_sub(usize::from(motion_h > 3))
            .max(bar_y0 + 1)
            .min(h);
        for y in bar_y0..bar_y1 {
            for dx in 0..bar_w {
                let x = (shift + dx) % w;
                let color = if dx < (bar_w / 3).max(1) {
                    motion_accent
                } else {
                    motion_bar
                };
                canvas.set_pixel(x, y, color);
            }
        }
    }

    let capture_start_us = sequence.saturating_mul(16_667);
    let timestamps = FrameTimestamps {
        capture_start_us,
        capture_done_us: capture_start_us.saturating_add(500),
    };

    RawFrame::new(sequence, dimensions, PixelFormat::Bgra8, timestamps, data)
}

/// Validates frame dimensions and byte size, returning `(width, height, pixel_count)`.
fn validate_frame_slice(
    data: &[u8],
    width: u32,
    height: u32,
    format: PixelFormat,
) -> Result<(usize, usize, usize), MediaError> {
    VideoDimensions::new(width, height)?;
    let expected =
        format
            .bytes_per_frame(width, height)
            .ok_or_else(|| MediaError::InvalidDimensions {
                width,
                height,
                reason: format!(
                    "dimensions are incompatible with pixel format {}",
                    format.ffmpeg_pix_fmt()
                ),
            })?;
    if data.len() != expected {
        return Err(MediaError::FrameSizeMismatch {
            expected,
            actual: data.len(),
        });
    }

    let w = usize::try_from(width).map_err(|_| MediaError::InvalidDimensions {
        width,
        height,
        reason: "width exceeds platform pointer size".to_string(),
    })?;
    let h = usize::try_from(height).map_err(|_| MediaError::InvalidDimensions {
        width,
        height,
        reason: "height exceeds platform pointer size".to_string(),
    })?;
    let pixel_count = w
        .checked_mul(h)
        .ok_or_else(|| MediaError::InvalidDimensions {
            width,
            height,
            reason: "pixel count overflow".to_string(),
        })?;
    Ok((w, h, pixel_count))
}

/// Extracts Rec.709 luma values in `[0.0, 255.0]` as compact `f32` samples after validating frame
/// dimensions and byte size.
fn extract_luma(
    data: &[u8],
    width: u32,
    height: u32,
    format: PixelFormat,
) -> Result<(usize, usize, Vec<f32>), MediaError> {
    let (w, h, pixel_count) = validate_frame_slice(data, width, height, format)?;

    let mut luma = Vec::with_capacity(pixel_count);
    match format {
        PixelFormat::Bgra8 => {
            for px in data.as_chunks::<4>().0 {
                let y = 0.2126_f32 * f32::from(px[2])
                    + 0.7152_f32 * f32::from(px[1])
                    + 0.0722_f32 * f32::from(px[0]);
                luma.push(y);
            }
        }
        PixelFormat::Rgb24 => {
            for px in data.as_chunks::<3>().0 {
                let y = 0.2126_f32 * f32::from(px[0])
                    + 0.7152_f32 * f32::from(px[1])
                    + 0.0722_f32 * f32::from(px[2]);
                luma.push(y);
            }
        }
        PixelFormat::Nv12 => {
            for &y in &data[..pixel_count] {
                luma.push(f32::from(y));
            }
        }
    }

    Ok((w, h, luma))
}

/// Computes Peak Signal-to-Noise Ratio (PSNR) in decibels over Rec.709 luma between `reference`
/// and `candidate`.
///
/// Returns [`f64::INFINITY`] when the mean squared error is exactly `0.0`, otherwise
/// `10.0 * log10(255.0^2 / mse)`.
///
/// # Errors
///
/// Returns [`MediaError::InvalidDimensions`] if `width`/`height` are zero or incompatible with
/// `format`, or [`MediaError::FrameSizeMismatch`] if either buffer length does not match the
/// expected byte size.
pub fn compute_psnr(
    reference: &[u8],
    candidate: &[u8],
    width: u32,
    height: u32,
    format: PixelFormat,
) -> Result<f64, MediaError> {
    let (_, _, ref_y) = extract_luma(reference, width, height, format)?;
    let (_, _, cand_y) = extract_luma(candidate, width, height, format)?;
    Ok(compute_psnr_from_luma(&ref_y, &cand_y))
}

fn compute_psnr_from_luma(ref_y: &[f32], cand_y: &[f32]) -> f64 {
    let mut sq_err = 0.0f64;
    for (&r, &c) in ref_y.iter().zip(cand_y.iter()) {
        let diff = f64::from(r - c);
        sq_err += diff * diff;
    }
    let mse = sq_err / (ref_y.len() as f64);
    if mse == 0.0 {
        f64::INFINITY
    } else {
        10.0 * ((255.0_f64 * 255.0_f64) / mse).log10()
    }
}

/// Computes mean windowed Structural Similarity Index (SSIM) over Rec.709 luma using 8x8
/// non-overlapping blocks and standard constants `C1 = (0.01 * 255)^2` and `C2 = (0.03 * 255)^2`.
///
/// Returns `1.0` for identical frames and a value bounded within `[-1.0, 1.0]`.
///
/// # Errors
///
/// Returns [`MediaError::InvalidDimensions`] if `width`/`height` are zero or incompatible with
/// `format`, or [`MediaError::FrameSizeMismatch`] if either buffer length does not match the
/// expected byte size.
pub fn compute_ssim(
    reference: &[u8],
    candidate: &[u8],
    width: u32,
    height: u32,
    format: PixelFormat,
) -> Result<f64, MediaError> {
    let (w, h, ref_y) = extract_luma(reference, width, height, format)?;
    let (_, _, cand_y) = extract_luma(candidate, width, height, format)?;
    Ok(compute_ssim_from_luma(&ref_y, &cand_y, w, h))
}

fn compute_ssim_from_luma(ref_y: &[f32], cand_y: &[f32], width: usize, height: usize) -> f64 {
    const WINDOW: usize = 8;
    const C1: f64 = (0.01 * 255.0) * (0.01 * 255.0);
    const C2: f64 = (0.03 * 255.0) * (0.03 * 255.0);

    let mut ssim_sum = 0.0f64;
    let mut block_count = 0usize;

    let mut y0 = 0usize;
    while y0 < height {
        let y1 = (y0 + WINDOW).min(height);
        let mut x0 = 0usize;
        while x0 < width {
            let x1 = (x0 + WINDOW).min(width);
            let n = ((y1 - y0) * (x1 - x0)) as f64;

            let mut sum_x = 0.0f64;
            let mut sum_y = 0.0f64;
            let mut sum_x2 = 0.0f64;
            let mut sum_y2 = 0.0f64;
            let mut sum_xy = 0.0f64;
            for y in y0..y1 {
                let row = y * width;
                let ref_row = &ref_y[row + x0..row + x1];
                let cand_row = &cand_y[row + x0..row + x1];
                for (&rx, &cy) in ref_row.iter().zip(cand_row.iter()) {
                    let x = f64::from(rx);
                    let y = f64::from(cy);
                    sum_x += x;
                    sum_y += y;
                    sum_x2 += x * x;
                    sum_y2 += y * y;
                    sum_xy += x * y;
                }
            }
            let mu_x = sum_x / n;
            let mu_y = sum_y / n;
            let var_x = (sum_x2 / n - mu_x * mu_x).max(0.0);
            let var_y = (sum_y2 / n - mu_y * mu_y).max(0.0);
            let cov_xy = sum_xy / n - mu_x * mu_y;

            let numerator = (2.0 * mu_x * mu_y + C1) * (2.0 * cov_xy + C2);
            let denominator = (mu_x * mu_x + mu_y * mu_y + C1) * (var_x + var_y + C2);
            let block_ssim = if denominator == 0.0 {
                1.0
            } else {
                (numerator / denominator).clamp(-1.0, 1.0)
            };

            ssim_sum += block_ssim;
            block_count += 1;
            x0 += WINDOW;
        }
        y0 += WINDOW;
    }

    if block_count == 0 {
        1.0
    } else {
        (ssim_sum / (block_count as f64)).clamp(-1.0, 1.0)
    }
}

/// Minimum Sobel gradient magnitude on the reference luma plane to classify a pixel as a strong
/// text or hairline UI edge for edge-contrast retention measurement.
const STRONG_EDGE_THRESHOLD: f32 = 60.0;

/// Objective text sharpness and edge-retention measurements comparing a candidate frame against
/// its reference frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextSharpnessMetrics {
    /// Mean Sobel gradient magnitude across interior pixels of the reference frame.
    pub reference_edge_energy: f64,
    /// Mean Sobel gradient magnitude across interior pixels of the candidate frame.
    pub candidate_edge_energy: f64,
    /// Ratio of candidate to reference edge energy (`1.0` when both frames match identically;
    /// safe finite fallback when `reference_edge_energy == 0.0`).
    pub sharpness_ratio: f64,
    /// Directional gradient retention in `[0.0, 1.0]` evaluated strictly on strong reference edges
    /// (`ref_grad >= 60.0`), preventing background noise or ringing from falsely inflating sharpness.
    pub edge_contrast_retention: f64,
}

#[inline(always)]
fn sobel_gradient_rows(top: &[f32], mid: &[f32], bot: &[f32], x: usize) -> (f32, f32) {
    let tl = top[x - 1];
    let tc = top[x];
    let tr = top[x + 1];
    let ml = mid[x - 1];
    let mr = mid[x + 1];
    let bl = bot[x - 1];
    let bc = bot[x];
    let br = bot[x + 1];

    let gx = -tl + tr - 2.0 * ml + 2.0 * mr - bl + br;
    let gy = -tl - 2.0 * tc - tr + bl + 2.0 * bc + br;
    (gx, gy)
}

/// Computes Sobel-based text sharpness and strong-edge contrast retention between `reference` and
/// `candidate` over Rec.709 luma.
///
/// # Errors
///
/// Returns [`MediaError::InvalidDimensions`] if `width`/`height` are zero or incompatible with
/// `format`, or [`MediaError::FrameSizeMismatch`] if either buffer length does not match the
/// expected byte size.
pub fn compute_text_sharpness(
    reference: &[u8],
    candidate: &[u8],
    width: u32,
    height: u32,
    format: PixelFormat,
) -> Result<TextSharpnessMetrics, MediaError> {
    let (w, h, ref_y) = extract_luma(reference, width, height, format)?;
    let (_, _, cand_y) = extract_luma(candidate, width, height, format)?;
    Ok(compute_text_sharpness_from_luma(&ref_y, &cand_y, w, h))
}

fn compute_text_sharpness_from_luma(
    ref_y: &[f32],
    cand_y: &[f32],
    width: usize,
    height: usize,
) -> TextSharpnessMetrics {
    if width < 3 || height < 3 {
        return TextSharpnessMetrics {
            reference_edge_energy: 0.0,
            candidate_edge_energy: 0.0,
            sharpness_ratio: 1.0,
            edge_contrast_retention: 1.0,
        };
    }

    let interior_count = ((width - 2) * (height - 2)) as f64;
    let mut ref_energy_sum = 0.0f64;
    let mut cand_energy_sum = 0.0f64;
    let mut strong_ref_sum = 0.0f64;
    let mut strong_retained_sum = 0.0f64;

    for y in 1..(height - 1) {
        let top_off = (y - 1) * width;
        let mid_off = y * width;
        let bot_off = (y + 1) * width;

        let r_top = &ref_y[top_off..top_off + width];
        let r_mid = &ref_y[mid_off..mid_off + width];
        let r_bot = &ref_y[bot_off..bot_off + width];
        let c_top = &cand_y[top_off..top_off + width];
        let c_mid = &cand_y[mid_off..mid_off + width];
        let c_bot = &cand_y[bot_off..bot_off + width];

        let mut row_ref_energy = 0.0f64;
        let mut row_cand_energy = 0.0f64;

        for x in 1..(width - 1) {
            let (rgx, rgy) = sobel_gradient_rows(r_top, r_mid, r_bot, x);
            let (cgx, cgy) = sobel_gradient_rows(c_top, c_mid, c_bot, x);

            // Max |gx|, |gy| <= 1020.0, so gx*gx + gy*gy <= 2.08e6 << f32::MAX (hardware fsqrt).
            let ref_mag = (rgx * rgx + rgy * rgy).sqrt();
            let cand_mag = (cgx * cgx + cgy * cgy).sqrt();
            row_ref_energy += f64::from(ref_mag);
            row_cand_energy += f64::from(cand_mag);

            if ref_mag >= STRONG_EDGE_THRESHOLD {
                let rgx64 = f64::from(rgx);
                let rgy64 = f64::from(rgy);
                let cgx64 = f64::from(cgx);
                let cgy64 = f64::from(cgy);
                let ref_mag64 = (rgx64 * rgx64 + rgy64 * rgy64).sqrt();
                let projected = (cgx64 * rgx64 + cgy64 * rgy64) / ref_mag64;
                let retained = (ref_mag64 - (projected - ref_mag64).abs()).max(0.0);
                strong_ref_sum += ref_mag64;
                strong_retained_sum += retained;
            }
        }

        ref_energy_sum += row_ref_energy;
        cand_energy_sum += row_cand_energy;
    }

    let reference_edge_energy = ref_energy_sum / interior_count;
    let candidate_edge_energy = cand_energy_sum / interior_count;

    let sharpness_ratio = if reference_edge_energy <= f64::EPSILON {
        if candidate_edge_energy <= f64::EPSILON {
            1.0
        } else {
            0.0
        }
    } else {
        candidate_edge_energy / reference_edge_energy
    };

    let edge_contrast_retention = if strong_ref_sum <= f64::EPSILON {
        if candidate_edge_energy <= f64::EPSILON {
            1.0
        } else {
            0.0
        }
    } else {
        (strong_retained_sum / strong_ref_sum).clamp(0.0, 1.0)
    };

    TextSharpnessMetrics {
        reference_edge_energy,
        candidate_edge_energy,
        sharpness_ratio,
        edge_contrast_retention,
    }
}

/// Combined objective frame quality report aggregating PSNR, SSIM, and text sharpness metrics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameQualityReport {
    /// Peak Signal-to-Noise Ratio in decibels (`f64::INFINITY` for lossless matches).
    pub psnr_db: f64,
    /// Mean windowed Structural Similarity Index in `[-1.0, 1.0]`.
    pub ssim: f64,
    /// Sobel-based text sharpness and strong-edge contrast retention measurements.
    pub sharpness: TextSharpnessMetrics,
}

/// Maximum allowed quality regression tolerances when comparing a candidate
/// [`FrameQualityReport`] against a reference baseline report.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QualityComparabilityThresholds {
    /// Maximum tolerated PSNR drop below the baseline in decibels (default `2.0` dB).
    pub max_psnr_delta_db: f64,
    /// Maximum tolerated SSIM drop below the baseline (default `0.03`).
    pub max_ssim_delta: f64,
    /// Maximum tolerated increase in sharpness ratio error `|1.0 - sharpness_ratio|` relative to
    /// the baseline (default `0.08`).
    pub max_sharpness_ratio_delta: f64,
}

impl Default for QualityComparabilityThresholds {
    fn default() -> Self {
        Self {
            max_psnr_delta_db: 2.0,
            max_ssim_delta: 0.03,
            max_sharpness_ratio_delta: 0.08,
        }
    }
}

impl FrameQualityReport {
    /// Returns `true` when `self` meets or stays within `thresholds` of `baseline` across PSNR,
    /// SSIM, and text sharpness ratio.
    ///
    /// Strictly superior candidate scores (higher PSNR, higher SSIM, or `sharpness_ratio` closer
    /// to `1.0`) always pass, while excessive blur or noisy edge overshoot fails.
    #[must_use]
    pub fn is_comparable_to(
        &self,
        baseline: &Self,
        thresholds: &QualityComparabilityThresholds,
    ) -> bool {
        if self.psnr_db.is_nan()
            || baseline.psnr_db.is_nan()
            || self.ssim.is_nan()
            || baseline.ssim.is_nan()
            || self.sharpness.sharpness_ratio.is_nan()
            || baseline.sharpness.sharpness_ratio.is_nan()
            || thresholds.max_psnr_delta_db.is_nan()
            || thresholds.max_ssim_delta.is_nan()
            || thresholds.max_sharpness_ratio_delta.is_nan()
            || thresholds.max_psnr_delta_db < 0.0
            || thresholds.max_ssim_delta < 0.0
            || thresholds.max_sharpness_ratio_delta < 0.0
        {
            return false;
        }

        let psnr_ok = if self.psnr_db >= baseline.psnr_db {
            true
        } else {
            (baseline.psnr_db - self.psnr_db) <= thresholds.max_psnr_delta_db
        };

        let ssim_ok = if self.ssim >= baseline.ssim {
            true
        } else {
            (baseline.ssim - self.ssim) <= thresholds.max_ssim_delta
        };

        let self_sharp_err = (1.0 - self.sharpness.sharpness_ratio).abs();
        let base_sharp_err = (1.0 - baseline.sharpness.sharpness_ratio).abs();
        let sharpness_ok = self_sharp_err <= base_sharp_err + thresholds.max_sharpness_ratio_delta;

        psnr_ok && ssim_ok && sharpness_ok
    }
}

/// Computes a full [`FrameQualityReport`] (PSNR, SSIM, and [`TextSharpnessMetrics`]) between
/// `reference` and `candidate` in a single luma-extraction pass.
///
/// # Errors
///
/// Returns [`MediaError::InvalidDimensions`] if `width`/`height` are zero or incompatible with
/// `format`, or [`MediaError::FrameSizeMismatch`] if either buffer length does not match the
/// expected byte size.
pub fn compare_frame_quality(
    reference: &[u8],
    candidate: &[u8],
    width: u32,
    height: u32,
    format: PixelFormat,
) -> Result<FrameQualityReport, MediaError> {
    let (w, h, ref_y) = extract_luma(reference, width, height, format)?;
    let (_, _, cand_y) = extract_luma(candidate, width, height, format)?;

    Ok(FrameQualityReport {
        psnr_db: compute_psnr_from_luma(&ref_y, &cand_y),
        ssim: compute_ssim_from_luma(&ref_y, &cand_y, w, h),
        sharpness: compute_text_sharpness_from_luma(&ref_y, &cand_y, w, h),
    })
}

/// Estimates inter-frame motion between consecutive frames `prev` and `curr` as the normalized
/// mean absolute Rec.709 luma difference in `[0.0, 1.0]`.
///
/// Returns `0.0` for identical static frames and `1.0` for maximally opposite frames, allowing the
/// adaptive quality controller to detect motion versus static desktop intervals directly from
/// raw frames.
///
/// # Errors
///
/// Returns [`MediaError::InvalidDimensions`] if `width`/`height` are zero or incompatible with
/// `format`, or [`MediaError::FrameSizeMismatch`] if either buffer length does not match the
/// expected byte size.
pub fn estimate_frame_motion(
    prev: &[u8],
    curr: &[u8],
    width: u32,
    height: u32,
    format: PixelFormat,
) -> Result<f64, MediaError> {
    let (_, _, pixel_count) = validate_frame_slice(prev, width, height, format)?;
    let _ = validate_frame_slice(curr, width, height, format)?;

    let abs_diff_sum: f64 = match format {
        PixelFormat::Nv12 => {
            let mut sum = 0u64;
            for (&a, &b) in prev[..pixel_count].iter().zip(&curr[..pixel_count]) {
                sum += u64::from(a.abs_diff(b));
            }
            sum as f64
        }
        PixelFormat::Bgra8 => {
            // Fixed-point Rec.709 weights scaled by 10_000 (2126 + 7152 + 722 = 10_000) for exact
            // zero-allocation integer streaming without 59 MB temporary Vec allocations.
            let mut sum = 0u64;
            for (p, c) in prev.as_chunks::<4>().0.iter().zip(curr.as_chunks::<4>().0) {
                let ya = 2126i32 * i32::from(p[2])
                    + 7152i32 * i32::from(p[1])
                    + 722i32 * i32::from(p[0]);
                let yb = 2126i32 * i32::from(c[2])
                    + 7152i32 * i32::from(c[1])
                    + 722i32 * i32::from(c[0]);
                sum += u64::from(ya.abs_diff(yb));
            }
            (sum as f64) / 10_000.0
        }
        PixelFormat::Rgb24 => {
            let mut sum = 0u64;
            for (p, c) in prev.as_chunks::<3>().0.iter().zip(curr.as_chunks::<3>().0) {
                let ya = 2126i32 * i32::from(p[0])
                    + 7152i32 * i32::from(p[1])
                    + 722i32 * i32::from(p[2]);
                let yb = 2126i32 * i32::from(c[0])
                    + 7152i32 * i32::from(c[1])
                    + 722i32 * i32::from(c[2]);
                sum += u64::from(ya.abs_diff(yb));
            }
            (sum as f64) / 10_000.0
        }
    };

    let normalized = abs_diff_sum / (pixel_count as f64 * 255.0);
    Ok(normalized.clamp(0.0, 1.0))
}
