use fast_image_resize::{FilterType as FirFilterType, ResizeAlg};
use image::{RgbaImage, imageops};

use crate::render::encode::resize_rgba;

/// Compute the focal-energy smart crop rectangle `(x, y, crop_w, crop_h)` without copying pixels.
/// Downsamples to a 64x64 luma grid via SIMD `Box` filter, computes Sobel gradient + 3x3 local
/// variance + gentle upper-center prior, then finds the maximum-energy window via a 2D SAT.
pub fn focal_crop_rect(img: &RgbaImage, target_aspect: f32) -> (u32, u32, u32, u32) {
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return (0, 0, w, h);
    }
    let current_aspect = w as f32 / h as f32;
    if (current_aspect - target_aspect).abs() < 0.08 {
        return (0, 0, w, h);
    }

    let (crop_w, crop_h) = if current_aspect < target_aspect {
        let ch = ((w as f32 / target_aspect).round() as u32).clamp(1, h);
        (w, ch)
    } else {
        let cw = ((h as f32 * target_aspect).round() as u32).clamp(1, w);
        (cw, h)
    };

    const GRID: usize = 64;
    let Ok(small) = resize_rgba(
        img,
        None,
        GRID as u32,
        GRID as u32,
        ResizeAlg::Convolution(FirFilterType::Box),
    ) else {
        let x0 = (w.saturating_sub(crop_w)) / 2;
        let y0 = (h.saturating_sub(crop_h)) / 2;
        return (x0, y0, crop_w, crop_h);
    };

    let mut luma = [0.0f32; GRID * GRID];
    let raw = small.as_raw();
    for (idx, p) in raw.as_chunks::<4>().0.iter().enumerate() {
        luma[idx] =
            (0.299 * f32::from(p[0]) + 0.587 * f32::from(p[1]) + 0.114 * f32::from(p[2])) / 255.0;
    }

    // Energy grid = Sobel edge magnitude + local variance, weighted by gentle center prior
    let mut energy = [0.0f32; GRID * GRID];
    for y in 0..GRID {
        for x in 0..GRID {
            let xm = x.saturating_sub(1);
            let xp = (x + 1).min(GRID - 1);
            let ym = y.saturating_sub(1);
            let yp = (y + 1).min(GRID - 1);

            let gx = -luma[ym * GRID + xm] + luma[ym * GRID + xp] - 2.0 * luma[y * GRID + xm]
                + 2.0 * luma[y * GRID + xp]
                - luma[yp * GRID + xm]
                + luma[yp * GRID + xp];
            let gy = -luma[ym * GRID + xm] - 2.0 * luma[ym * GRID + x] - luma[ym * GRID + xp]
                + luma[yp * GRID + xm]
                + 2.0 * luma[yp * GRID + x]
                + luma[yp * GRID + xp];
            let grad = gx.abs() + gy.abs();

            let mut sum = 0.0f32;
            let mut sum_sq = 0.0f32;
            for ny in ym..=yp {
                for nx in xm..=xp {
                    let v = luma[ny * GRID + nx];
                    sum += v;
                    sum_sq += v * v;
                }
            }
            let count = ((yp - ym + 1) * (xp - xm + 1)) as f32;
            let mean = sum / count;
            let var = (sum_sq / count - mean * mean).max(0.0);

            let dx = (x as f32 / (GRID - 1) as f32) - 0.5;
            let dy = (y as f32 / (GRID - 1) as f32) - 0.42;
            let prior = (-(dx * dx + dy * dy) / 0.75).exp();

            energy[y * GRID + x] = (grad + 2.5 * var.sqrt()) * (0.55 + 0.45 * prior);
        }
    }

    const STRIDE: usize = GRID + 1;
    let mut sat = [0.0f32; STRIDE * STRIDE];
    for y in 0..GRID {
        let mut row_acc = 0.0f32;
        for x in 0..GRID {
            row_acc += energy[y * GRID + x];
            sat[(y + 1) * STRIDE + (x + 1)] = sat[y * STRIDE + (x + 1)] + row_acc;
        }
    }

    let win_w = (((crop_w as f32 / w as f32) * GRID as f32).round() as usize).clamp(1, GRID);
    let win_h = (((crop_h as f32 / h as f32) * GRID as f32).round() as usize).clamp(1, GRID);

    let mut best_score = -1.0f32;
    let mut best_gx = 0usize;
    let mut best_gy = 0usize;

    for gy in 0..=(GRID - win_h) {
        for gx in 0..=(GRID - win_w) {
            let score = sat[(gy + win_h) * STRIDE + (gx + win_w)]
                - sat[gy * STRIDE + (gx + win_w)]
                - sat[(gy + win_h) * STRIDE + gx]
                + sat[gy * STRIDE + gx];
            if score > best_score {
                best_score = score;
                best_gx = gx;
                best_gy = gy;
            }
        }
    }

    let x0 = ((best_gx as f32 / GRID as f32) * w as f32).round() as u32;
    let y0 = ((best_gy as f32 / GRID as f32) * h as f32).round() as u32;
    let x0 = x0.min(w.saturating_sub(crop_w));
    let y0 = y0.min(h.saturating_sub(crop_h));

    (x0, y0, crop_w, crop_h)
}

/// Focal-energy smart crop (/q c), returning a cropped `RgbaImage`.
pub fn focal_crop(img: &RgbaImage, target_aspect: f32) -> RgbaImage {
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return img.clone();
    }
    let (x0, y0, cw, ch) = focal_crop_rect(img, target_aspect);
    if x0 == 0 && y0 == 0 && cw == w && ch == h {
        return img.clone();
    }
    imageops::crop_imm(img, x0, y0, cw, ch).to_image()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn focal_crop_locks_onto_high_contrast_region() {
        // Tall 100x300 uniform gray image with a high-contrast checkerboard near the bottom (y=220..260)
        let mut img = RgbaImage::from_pixel(100, 300, Rgba([40, 40, 40, 255]));
        for y in 220..260 {
            for x in 20..80 {
                let c = if (x + y) % 2 == 0 { 255 } else { 0 };
                img.put_pixel(x, y, Rgba([c, c, c, 255]));
            }
        }
        let cropped = focal_crop(&img, 2.0);
        assert_eq!(cropped.width(), 100);
        assert_eq!(cropped.height(), 50);
        // The cropped strip must contain bright white pixels from the checkerboard
        let white_pixels = cropped.pixels().filter(|p| p.0[0] > 200).count();
        assert!(
            white_pixels > 200,
            "expected focal strip to capture target region, got {white_pixels}"
        );
    }
}
