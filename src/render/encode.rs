use std::io::Cursor;

use image::{ImageFormat, RgbaImage, imageops};
use tiny_skia::Pixmap;

use crate::error::{AppError, AppResult};

const TELEGRAM_STICKER_MAX_BYTES: usize = 510 * 1024;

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
            let a_u32 = u32::from(a);
            d[0] = ((u32::from(s[0]) * 255 + a_u32 / 2) / a_u32).min(255) as u8;
            d[1] = ((u32::from(s[1]) * 255 + a_u32 / 2) / a_u32).min(255) as u8;
            d[2] = ((u32::from(s[2]) * 255 + a_u32 / 2) / a_u32).min(255) as u8;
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
        let a = u32::from(s[3]);
        d[0] = ((u32::from(s[0]) * a + 127) / 255) as u8;
        d[1] = ((u32::from(s[1]) * a + 127) / 255) as u8;
        d[2] = ((u32::from(s[2]) * a + 127) / 255) as u8;
        d[3] = s[3];
    }
    Some(pixmap)
}

pub fn encode_png(img: &RgbaImage) -> AppResult<Vec<u8>> {
    let mut cursor = Cursor::new(Vec::new());
    img.write_to(&mut cursor, ImageFormat::Png)
        .map_err(|err| AppError::Render(format!("PNG encode failed: {err}")))?;
    Ok(cursor.into_inner())
}

/// Encode as Telegram static WebP sticker (`<= 512x512`, `<= 512 KB`).
/// When `exact_512_edge` is true (required by Telegram's `createNewStickerSet`/`addStickerToSet`),
/// scales uniformly so `max(width, height) == 512`.
pub fn encode_webp_sticker(
    img: &RgbaImage,
    exact_512_edge: bool,
) -> AppResult<(Vec<u8>, u32, u32)> {
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return Err(AppError::Render("cannot encode 0-sized sticker".to_owned()));
    }

    let max_edge = w.max(h);
    let fitted = if max_edge > 512 || (exact_512_edge && max_edge != 512) {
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
        imageops::resize(img, nw, nh, imageops::FilterType::Lanczos3)
    } else {
        img.clone()
    };

    let (fw, fh) = (fitted.width(), fitted.height());
    let encoder = webp::Encoder::from_rgba(fitted.as_raw(), fw, fh);

    // Try lossless first for razor-sharp text bubbles; fall back to high-quality lossy VP8+alpha if > 510 KB
    let lossless = encoder.encode_lossless();
    if lossless.len() <= TELEGRAM_STICKER_MAX_BYTES {
        return Ok((lossless.to_vec(), fw, fh));
    }

    for quality in [90.0f32, 82.0, 72.0, 60.0] {
        let lossy = encoder.encode(quality);
        if lossy.len() <= TELEGRAM_STICKER_MAX_BYTES {
            return Ok((lossy.to_vec(), fw, fh));
        }
    }

    let fallback = encoder.encode(50.0);
    Ok((fallback.to_vec(), fw, fh))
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
        let (bytes, w, h) = encode_webp_sticker(&img, true).unwrap();
        assert!(bytes.starts_with(b"RIFF"));
        assert_eq!(w, 512);
        assert_eq!(h, 256);
    }
}
