use std::borrow::Cow;

use fast_image_resize::images::{Image, ImageRef};
use fast_image_resize::{
    FilterType as FirFilterType, PixelType, ResizeAlg, ResizeOptions, Resizer,
};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder, RgbImage, RgbaImage};
use tiny_skia::Pixmap;

use crate::error::{AppError, AppResult};

const TELEGRAM_STICKER_MAX_BYTES: usize = 510 * 1024;
const TELEGRAM_STICKER_HARD_MAX_BYTES: usize = 512 * 1024;

/// Fixed-point 16.16 reciprocal lookup table for straight-alpha unpremultiplication:
/// `UNPREMUL_LUT[a] = round((255 << 16) / a)`.
static UNPREMUL_LUT: [u32; 256] = {
    let mut lut = [0u32; 256];
    let mut a = 1u32;
    while a < 256 {
        lut[a as usize] = ((255u32 << 16) + a / 2) / a;
        a += 1;
    }
    lut
};

/// Exact division by 255 with rounding for products `x = a * b` where `a, b in 0..=255`.
#[inline(always)]
pub fn div_255(x: u32) -> u32 {
    let t = x + 128;
    (t + (t >> 8)) >> 8
}

/// SIMD-accelerated RGBA resize with optional zero-copy source crop rectangle.
pub fn resize_rgba(
    img: &RgbaImage,
    crop_rect: Option<(u32, u32, u32, u32)>,
    dst_w: u32,
    dst_h: u32,
    alg: ResizeAlg,
) -> AppResult<RgbaImage> {
    let dst_w = dst_w.max(1);
    let dst_h = dst_h.max(1);
    let src = ImageRef::new(img.width(), img.height(), img.as_raw(), PixelType::U8x4)
        .map_err(|err| AppError::Render(format!("resize src image invalid: {err}")))?;
    let mut dst = Image::new(dst_w, dst_h, PixelType::U8x4);
    let mut opts = ResizeOptions::new().resize_alg(alg);
    if let Some((x, y, cw, ch)) = crop_rect {
        opts = opts.crop(f64::from(x), f64::from(y), f64::from(cw), f64::from(ch));
    }
    let mut resizer = Resizer::new();
    resizer
        .resize(&src, &mut dst, Some(&opts))
        .map_err(|err| AppError::Render(format!("SIMD image resize failed: {err}")))?;
    RgbaImage::from_raw(dst_w, dst_h, dst.into_vec())
        .ok_or_else(|| AppError::Render("resized buffer dimensions mismatch".to_owned()))
}

/// Convert a premultiplied tiny-skia Pixmap into a straight-alpha RgbaImage.
/// Critical to avoid dark halos when encoding to PNG or WebP!
pub fn pixmap_to_straight_rgba(pixmap: &Pixmap) -> RgbaImage {
    let w = pixmap.width();
    let h = pixmap.height();
    let src = pixmap.data();
    let mut dst = vec![0u8; src.len()];

    for (s, d) in src
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<4>().0.iter_mut())
    {
        let a = s[3];
        if a == 0 {
            d.copy_from_slice(&[0, 0, 0, 0]);
        } else if a == 255 {
            d.copy_from_slice(s);
        } else {
            let inv = UNPREMUL_LUT[usize::from(a)];
            d[0] = ((u32::from(s[0]) * inv + (1 << 15)) >> 16).min(255) as u8;
            d[1] = ((u32::from(s[1]) * inv + (1 << 15)) >> 16).min(255) as u8;
            d[2] = ((u32::from(s[2]) * inv + (1 << 15)) >> 16).min(255) as u8;
            d[3] = a;
        }
    }

    RgbaImage::from_raw(w, h, dst).expect("pixmap dimensions match buffer")
}

/// Convert a straight-alpha RgbaImage into a premultiplied tiny-skia Pixmap.
pub fn straight_rgba_to_pixmap(img: &RgbaImage) -> Option<Pixmap> {
    let mut pixmap = Pixmap::new(img.width(), img.height())?;
    let src = img.as_raw();
    let dst = pixmap.data_mut();
    for (s, d) in src
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<4>().0.iter_mut())
    {
        let a = s[3];
        if a == 0 {
            d.copy_from_slice(&[0, 0, 0, 0]);
        } else if a == 255 {
            d.copy_from_slice(s);
        } else {
            let a_u32 = u32::from(a);
            d[0] = div_255(u32::from(s[0]) * a_u32) as u8;
            d[1] = div_255(u32::from(s[1]) * a_u32) as u8;
            d[2] = div_255(u32::from(s[2]) * a_u32) as u8;
            d[3] = a;
        }
    }
    Some(pixmap)
}

pub fn encode_png(img: &RgbaImage) -> AppResult<Vec<u8>> {
    let est = (img.width() as usize)
        .saturating_mul(img.height() as usize)
        .clamp(4096, 2 * 1024 * 1024);
    let mut buf = Vec::with_capacity(est);
    let encoder = PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, PngFilterType::Sub);
    encoder
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            ExtendedColorType::Rgba8,
        )
        .map_err(|err| AppError::Render(format!("PNG encode failed: {err}")))?;
    Ok(buf)
}

/// Encode as JPEG for Telegram `InlineQueryResultPhoto`.
/// JPEG has no alpha channel, so composite the RGBA card over the opaque
/// dark card background `[15, 18, 26]` first.
pub fn encode_jpeg(img: &RgbaImage, quality: u8) -> AppResult<Vec<u8>> {
    let bg = [15u8, 18, 26];
    let mut rgb = RgbImage::new(img.width(), img.height());
    for (src, dst) in img.pixels().zip(rgb.pixels_mut()) {
        let [r, g, b, a] = src.0;
        let blend = |c: u8, bg: u8| {
            div_255(u32::from(c) * u32::from(a) + u32::from(bg) * u32::from(255 - a)) as u8
        };
        dst.0 = [blend(r, bg[0]), blend(g, bg[1]), blend(b, bg[2])];
    }

    let est = (img.width() as usize)
        .saturating_mul(img.height() as usize)
        .clamp(4096, 2 * 1024 * 1024);
    let mut buf = Vec::with_capacity(est);
    let encoder = JpegEncoder::new_with_quality(&mut buf, quality);
    encoder
        .write_image(
            rgb.as_raw(),
            img.width(),
            img.height(),
            ExtendedColorType::Rgb8,
        )
        .map_err(|err| AppError::Render(format!("JPEG encode failed: {err}")))?;
    Ok(buf)
}

/// Walk the RIFF/WEBP chunk table and report whether a lossless `VP8L` chunk is
/// present. Bounds checked at every step (no panics on short or corrupt input);
/// an odd chunk size consumes the single trailing padding byte.
pub fn webp_is_lossless(bytes: &[u8]) -> bool {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return false;
    }
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let fourcc = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        if fourcc == b"VP8L" {
            return true;
        }
        // Payload plus one padding byte when the chunk size is odd.
        let next = pos
            .saturating_add(8)
            .saturating_add(size)
            .saturating_add(size & 1);
        if next > bytes.len() {
            return false;
        }
        pos = next;
    }
    false
}

/// Shared lossy VP8+alpha fallback config: sharp YUV, method 4, aggressive alpha
/// compression. Falls back to the plain quality path when config init or
/// `encode_advanced` fails.
fn encode_webp_lossy(raw: &[u8], fw: u32, fh: u32, quality: f32) -> Vec<u8> {
    let encoder = webp::Encoder::from_rgba(raw, fw, fh);
    let mut cfg = match webp::WebPConfig::new() {
        Ok(cfg) => cfg,
        Err(_) => return encoder.encode(quality).to_vec(),
    };
    cfg.lossless = 0;
    cfg.alpha_compression = 1;
    cfg.use_sharp_yuv = 1;
    cfg.method = 4;
    cfg.quality = quality;
    match encoder.encode_advanced(&cfg) {
        Ok(memory) => memory.to_vec(),
        Err(_) => encoder.encode(quality).to_vec(),
    }
}

/// Encode as Telegram static WebP sticker (`<= 512x512`, `<= 512 KiB`).
/// When `exact_512_edge` is true (required by Telegram's `createNewStickerSet`/`addStickerToSet`),
/// scales uniformly so `max(width, height) == 512`.
/// Lossless is always attempted first, so quote cards with a compact embedded photo keep 100%
/// lossless text sharpness whenever the buffer fits under the 510 KiB target ceiling; otherwise
/// the encoder walks progressively lower lossy qualities, then a low-bit RGB quantized retry,
/// and finally enforces the hard 512 KiB gate. `_has_photo` is retained (unused) so existing
/// call sites keep compiling unchanged.
pub fn encode_webp_sticker(
    img: &RgbaImage,
    exact_512_edge: bool,
    _has_photo: bool,
) -> AppResult<(Vec<u8>, u32, u32)> {
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return Err(AppError::Render("cannot encode 0-sized sticker".to_owned()));
    }

    let max_edge = w.max(h);
    let fitted: Cow<'_, RgbaImage> = if max_edge > 512 || (exact_512_edge && max_edge != 512) {
        let factor = 512.0 / max_edge as f32;
        let nw = if w >= h {
            512
        } else {
            ((w as f32 * factor).round() as u32).clamp(1, 512)
        };
        let nh = if h >= w {
            512
        } else {
            ((h as f32 * factor).round() as u32).clamp(1, 512)
        };
        Cow::Owned(resize_rgba(
            img,
            None,
            nw,
            nh,
            ResizeAlg::Convolution(FirFilterType::Lanczos3),
        )?)
    } else {
        Cow::Borrowed(img)
    };

    let (fw, fh) = (fitted.width(), fitted.height());
    // Telegram iOS overlaps inline keyboards (`Story | PNG | В паке`) onto the bottom of
    // ultra-short wide stickers (e.g. single-line 512x120 quotes) when the sticker's rendered
    // height is smaller than the reply header / minimum bubble height. Keep the bubble compact
    // but ensure a minimum transparent canvas height (`>= 3/8` of width, e.g. 192px at 512px)
    // so iOS places the inline keyboard cleanly below the quote bubble.
    let min_h = ((fw * 3) / 8).clamp(1, 512);
    let padded: Cow<'_, RgbaImage> = if fh < min_h {
        let mut canvas = RgbaImage::new(fw, min_h);
        let y_off = (min_h - fh) / 3;
        image::imageops::overlay(&mut canvas, fitted.as_ref(), 0, i64::from(y_off));
        Cow::Owned(canvas)
    } else {
        fitted
    };

    let (fw, fh) = (padded.width(), padded.height());
    let encoder = webp::Encoder::from_rgba(padded.as_raw(), fw, fh);

    // Always try lossless first, even when a photo is embedded: quote cards with a compact
    // photo region keep razor sharp text as long as the lossless buffer fits under 510 KiB.
    let mut smallest: Option<Vec<u8>> = None;
    if let Ok(lossless) = encoder.encode_simple(true, 75.0) {
        let bytes = lossless.to_vec();
        if bytes.len() <= TELEGRAM_STICKER_MAX_BYTES {
            return Ok((bytes, fw, fh));
        }
        smallest = Some(bytes);
    }

    for quality in [88.0f32, 78.0, 68.0, 56.0, 44.0, 32.0, 20.0] {
        let bytes = encode_webp_lossy(padded.as_raw(), fw, fh, quality);
        if bytes.len() <= TELEGRAM_STICKER_MAX_BYTES {
            return Ok((bytes, fw, fh));
        }
        if smallest.as_ref().is_none_or(|cur| bytes.len() < cur.len()) {
            smallest = Some(bytes);
        }
    }

    // Still over the target ceiling: gently quantize the low RGB bits (alpha stays intact)
    // and retry with sharp YUV at low quality until a buffer fits under the hard 512 KiB gate.
    let quantized: Vec<u8> = padded
        .as_raw()
        .iter()
        .enumerate()
        .map(|(i, &byte)| if i % 4 < 3 { byte & 0xF0 } else { byte })
        .collect();
    for quality in [36.0f32, 24.0, 14.0] {
        let bytes = encode_webp_lossy(&quantized, fw, fh, quality);
        if bytes.len() <= TELEGRAM_STICKER_HARD_MAX_BYTES {
            return Ok((bytes, fw, fh));
        }
        if smallest.as_ref().is_none_or(|cur| bytes.len() < cur.len()) {
            smallest = Some(bytes);
        }
    }

    // Hard 512 KiB gate: track the smallest buffer produced and never return `Ok` with more
    // than 512 * 1024 bytes.
    let smallest =
        smallest.ok_or_else(|| AppError::Render("WebP encoding produced no output".to_owned()))?;
    if smallest.len() > TELEGRAM_STICKER_HARD_MAX_BYTES {
        let len = smallest.len();
        return Err(AppError::Render(format!(
            "WebP sticker exceeds 512 KiB limit ({} bytes)",
            len
        )));
    }
    Ok((smallest, fw, fh))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn premultiply_demultiply_roundtrip_preserves_colors() {
        let mut img = RgbaImage::new(4, 4);
        img.put_pixel(0, 0, Rgba([200, 100, 50, 128]));
        img.put_pixel(1, 0, Rgba([255, 255, 255, 255]));
        img.put_pixel(2, 0, Rgba([10, 20, 30, 0]));
        let pm = straight_rgba_to_pixmap(&img).unwrap();
        let back = pixmap_to_straight_rgba(&pm);
        let p0 = back.get_pixel(0, 0).0;
        assert!((i16::from(p0[0]) - 200).abs() <= 2);
        assert!((i16::from(p0[1]) - 100).abs() <= 2);
        assert!((i16::from(p0[2]) - 50).abs() <= 2);
        assert_eq!(p0[3], 128);
        assert_eq!(back.get_pixel(1, 0).0, [255, 255, 255, 255]);
        assert_eq!(back.get_pixel(2, 0).0, [0, 0, 0, 0]);
    }

    #[test]
    fn webp_sticker_enforces_exact_512_edge_for_packs() {
        let img = RgbaImage::from_pixel(260, 130, Rgba([30, 24, 46, 240]));
        let (bytes, w, h) = encode_webp_sticker(&img, true, false).unwrap();
        assert!(bytes.starts_with(b"RIFF"));
        assert_eq!(w, 512);
        assert_eq!(h, 256);
    }

    #[test]
    fn webp_sticker_pads_ultra_short_quotes_for_ios_keyboard_clearance() {
        let img = RgbaImage::from_pixel(512, 110, Rgba([30, 24, 46, 240]));
        let (bytes, w, h) = encode_webp_sticker(&img, false, false).unwrap();
        assert!(bytes.starts_with(b"RIFF"));
        assert_eq!(w, 512);
        assert_eq!(h, 192);
    }

    #[test]
    fn webp_sticker_prefers_lossless_even_when_has_photo_is_true() {
        let mut img = RgbaImage::from_pixel(400, 260, Rgba([30, 24, 46, 255]));
        // Crisp white text-like bars.
        for row in 0..6u32 {
            let y = 24 + row * 32;
            for x in 24..360 {
                img.put_pixel(x, y, Rgba([255, 255, 255, 255]));
                img.put_pixel(x, y + 1, Rgba([255, 255, 255, 255]));
            }
        }
        // Small gradient patch (photo-like region).
        for y in 180..240u32 {
            for x in 40..120u32 {
                let t = (x - 40) as f32 / 80.0;
                let r = (255.0 * t) as u8;
                img.put_pixel(x, y, Rgba([r, 120, 200, 255]));
            }
        }
        let (bytes, _, _) = encode_webp_sticker(&img, false, true).unwrap();
        assert!(webp_is_lossless(&bytes));
        assert!(bytes.len() <= 512 * 1024);
    }

    fn xorshift64(state: &mut u64) -> u64 {
        let mut x = *state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *state = x;
        x
    }

    #[test]
    fn webp_sticker_enforces_hard_512kib_ceiling_on_noise() {
        let mut img = RgbaImage::new(512, 512);
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        for y in 0..512u32 {
            for x in 0..512u32 {
                let r = xorshift64(&mut state);
                let g = xorshift64(&mut state);
                let b = xorshift64(&mut state);
                img.put_pixel(
                    x,
                    y,
                    Rgba([(r & 0xFF) as u8, (g & 0xFF) as u8, (b & 0xFF) as u8, 255]),
                );
            }
        }
        match encode_webp_sticker(&img, true, true) {
            Ok((bytes, w, h)) => {
                assert!(
                    bytes.len() <= 512 * 1024,
                    "WebP sticker exceeded 512 KiB: {} bytes",
                    bytes.len()
                );
                assert_eq!(w, 512);
                assert_eq!(h, 512);
            }
            Err(err) => {
                let msg = err.to_string();
                assert!(
                    msg.contains("512 KiB"),
                    "unexpected error from encode_webp_sticker: {msg}"
                );
            }
        }
    }

    #[test]
    fn webp_is_lossless_rejects_short_or_corrupt_buffers() {
        // Empty.
        assert!(!webp_is_lossless(&[]));
        // Truncated header (fewer than 12 bytes).
        assert!(!webp_is_lossless(b"RIFF\x28\x00\x00\x00"));
        // Non-RIFF container.
        let mut not_riff = Vec::new();
        not_riff.extend_from_slice(b"PK\x03\x04WEBPVP8L");
        assert!(!webp_is_lossless(&not_riff));
        // Lossy VP8 chunk.
        let mut vp8 = Vec::new();
        vp8.extend_from_slice(b"RIFF");
        vp8.extend_from_slice(&0u32.to_le_bytes());
        vp8.extend_from_slice(b"WEBP");
        vp8.extend_from_slice(b"VP8 ");
        vp8.extend_from_slice(&10u32.to_le_bytes());
        vp8.extend_from_slice(&[0u8; 10]);
        assert!(!webp_is_lossless(&vp8));
        // Odd sized leading chunk consumes its padding byte, then VP8L is found.
        let mut odd_then_vp8l = Vec::new();
        odd_then_vp8l.extend_from_slice(b"RIFF");
        odd_then_vp8l.extend_from_slice(&0u32.to_le_bytes());
        odd_then_vp8l.extend_from_slice(b"WEBP");
        odd_then_vp8l.extend_from_slice(b"ICCP");
        odd_then_vp8l.extend_from_slice(&7u32.to_le_bytes());
        odd_then_vp8l.extend_from_slice(&[1u8; 7]);
        odd_then_vp8l.push(0); // padding for the odd chunk size
        odd_then_vp8l.extend_from_slice(b"VP8L");
        odd_then_vp8l.extend_from_slice(&4u32.to_le_bytes());
        odd_then_vp8l.extend_from_slice(&[2u8; 4]);
        assert!(webp_is_lossless(&odd_then_vp8l));
    }
}
