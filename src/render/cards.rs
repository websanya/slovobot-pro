use std::sync::Arc;

use fast_image_resize::{FilterType as FirFilterType, ResizeAlg};
use image::RgbaImage;
use tiny_skia::{
    Color, FillRule, GradientStop, LinearGradient, Mask, Paint, Path, PathBuilder, Pixmap,
    PixmapPaint, Point, RadialGradient, SpreadMode, Stroke, Transform,
};

use crate::error::{AppError, AppResult};
use crate::render::QuoteBackdrop;
use crate::render::encode::{resize_rgba, straight_rgba_to_pixmap};

/// Build a rounded rectangle path with independent corner radii.
#[allow(clippy::too_many_arguments)]
pub fn rounded_rect_path(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    tl: f32,
    tr: f32,
    br: f32,
    bl: f32,
) -> Option<Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let max_r = (w * 0.5).min(h * 0.5);
    let tl = tl.clamp(0.0, max_r);
    let tr = tr.clamp(0.0, max_r);
    let br = br.clamp(0.0, max_r);
    let bl = bl.clamp(0.0, max_r);
    let k = 0.552_284_8f32;

    let mut pb = PathBuilder::new();
    pb.move_to(x + tl, y);
    pb.line_to(x + w - tr, y);
    if tr > 0.0 {
        pb.cubic_to(
            x + w - tr * (1.0 - k),
            y,
            x + w,
            y + tr * (1.0 - k),
            x + w,
            y + tr,
        );
    }
    pb.line_to(x + w, y + h - br);
    if br > 0.0 {
        pb.cubic_to(
            x + w,
            y + h - br * (1.0 - k),
            x + w - br * (1.0 - k),
            y + h,
            x + w - br,
            y + h,
        );
    }
    pb.line_to(x + bl, y + h);
    if bl > 0.0 {
        pb.cubic_to(
            x + bl * (1.0 - k),
            y + h,
            x,
            y + h - bl * (1.0 - k),
            x,
            y + h - bl,
        );
    }
    pb.line_to(x, y + tl);
    if tl > 0.0 {
        pb.cubic_to(x, y + tl * (1.0 - k), x + tl * (1.0 - k), y, x + tl, y);
    }
    pb.close();
    pb.finish()
}

/// Paint a full-canvas decorative backdrop (`Aurora`, `Mesh`, or `Doodle`) for `/q i` and `/q s`.
pub fn paint_backdrop(pixmap: &mut Pixmap, backdrop: QuoteBackdrop) {
    let w = pixmap.width() as f32;
    let h = pixmap.height() as f32;
    let Some(full_rect) = tiny_skia::Rect::from_xywh(0.0, 0.0, w, h) else {
        return;
    };

    match backdrop {
        QuoteBackdrop::Aurora => {
            if let Some(base) = LinearGradient::new(
                Point::from_xy(0.0, 0.0),
                Point::from_xy(w, h),
                vec![
                    GradientStop::new(0.0, Color::from_rgba8(14, 15, 34, 255)),
                    GradientStop::new(0.55, Color::from_rgba8(19, 17, 46, 255)),
                    GradientStop::new(1.0, Color::from_rgba8(10, 22, 38, 255)),
                ],
                SpreadMode::Pad,
                Transform::identity(),
            ) {
                let paint = Paint {
                    shader: base,
                    ..Paint::default()
                };
                pixmap.fill_rect(full_rect, &paint, Transform::identity(), None);
            }
            let min_dim = w.min(h);
            draw_radial_orb(
                pixmap,
                w * 0.18,
                h * 0.22,
                min_dim * 0.65,
                (118, 76, 245, 130),
            );
            draw_radial_orb(
                pixmap,
                w * 0.85,
                h * 0.28,
                min_dim * 0.58,
                (42, 186, 212, 115),
            );
            draw_radial_orb(
                pixmap,
                w * 0.52,
                h * 0.84,
                min_dim * 0.68,
                (186, 68, 176, 95),
            );
        }
        QuoteBackdrop::Mesh => {
            if let Some(base) = LinearGradient::new(
                Point::from_xy(0.0, 0.0),
                Point::from_xy(w, h),
                vec![
                    GradientStop::new(0.0, Color::from_rgba8(24, 16, 44, 255)),
                    GradientStop::new(0.5, Color::from_rgba8(38, 20, 56, 255)),
                    GradientStop::new(1.0, Color::from_rgba8(16, 28, 52, 255)),
                ],
                SpreadMode::Pad,
                Transform::identity(),
            ) {
                let paint = Paint {
                    shader: base,
                    ..Paint::default()
                };
                pixmap.fill_rect(full_rect, &paint, Transform::identity(), None);
            }
            let min_dim = w.min(h);
            draw_radial_orb(
                pixmap,
                w * 0.12,
                h * 0.78,
                min_dim * 0.72,
                (238, 108, 138, 118),
            );
            draw_radial_orb(
                pixmap,
                w * 0.82,
                h * 0.18,
                min_dim * 0.66,
                (112, 92, 248, 128),
            );
            draw_radial_orb(
                pixmap,
                w * 0.74,
                h * 0.82,
                min_dim * 0.55,
                (64, 198, 182, 104),
            );
        }
        QuoteBackdrop::Doodle => {
            if let Some(base) = LinearGradient::new(
                Point::from_xy(0.0, 0.0),
                Point::from_xy(w, h),
                vec![
                    GradientStop::new(0.0, Color::from_rgba8(16, 22, 34, 255)),
                    GradientStop::new(1.0, Color::from_rgba8(12, 17, 28, 255)),
                ],
                SpreadMode::Pad,
                Transform::identity(),
            ) {
                let paint = Paint {
                    shader: base,
                    ..Paint::default()
                };
                pixmap.fill_rect(full_rect, &paint, Transform::identity(), None);
            }
            let step = (w.min(h) / 9.0).clamp(44.0, 96.0);
            let mut stroke_paint = Paint::default();
            stroke_paint.set_color_rgba8(180, 200, 255, 18);
            stroke_paint.anti_alias = true;
            let stroke = Stroke {
                width: (step * 0.035).max(1.2),
                ..Stroke::default()
            };

            let cols = (w / step).ceil() as i32 + 1;
            let rows = (h / step).ceil() as i32 + 1;
            for row in 0..rows {
                for col in 0..cols {
                    let cx = col as f32 * step + if row % 2 == 1 { step * 0.5 } else { 0.0 };
                    let cy = row as f32 * step;
                    let kind = ((row * 7 + col * 13).unsigned_abs()) % 4;
                    let r = step * 0.17;
                    match kind {
                        0 => {
                            if let Some(p) = PathBuilder::from_circle(cx, cy, r) {
                                pixmap.stroke_path(
                                    &p,
                                    &stroke_paint,
                                    &stroke,
                                    Transform::identity(),
                                    None,
                                );
                            }
                        }
                        1 => {
                            let mut pb = PathBuilder::new();
                            pb.move_to(cx, cy - r);
                            pb.line_to(cx + r, cy);
                            pb.line_to(cx, cy + r);
                            pb.line_to(cx - r, cy);
                            pb.close();
                            if let Some(p) = pb.finish() {
                                pixmap.stroke_path(
                                    &p,
                                    &stroke_paint,
                                    &stroke,
                                    Transform::identity(),
                                    None,
                                );
                            }
                        }
                        2 => {
                            if let Some(p) = rounded_rect_path(
                                cx - r,
                                cy - r * 0.72,
                                r * 2.0,
                                r * 1.44,
                                r * 0.45,
                                r * 0.45,
                                r * 0.45,
                                r * 0.2,
                            ) {
                                pixmap.stroke_path(
                                    &p,
                                    &stroke_paint,
                                    &stroke,
                                    Transform::identity(),
                                    None,
                                );
                            }
                        }
                        _ => {
                            let mut pb = PathBuilder::new();
                            pb.move_to(cx - r * 0.7, cy);
                            pb.line_to(cx + r * 0.7, cy);
                            pb.move_to(cx, cy - r * 0.7);
                            pb.line_to(cx, cy + r * 0.7);
                            if let Some(p) = pb.finish() {
                                pixmap.stroke_path(
                                    &p,
                                    &stroke_paint,
                                    &stroke,
                                    Transform::identity(),
                                    None,
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

fn draw_radial_orb(pixmap: &mut Pixmap, cx: f32, cy: f32, radius: f32, rgba: (u8, u8, u8, u8)) {
    let Some(circle) = PathBuilder::from_circle(cx, cy, radius) else {
        return;
    };
    let Some(grad) = RadialGradient::new(
        Point::from_xy(cx, cy),
        0.0,
        Point::from_xy(cx, cy),
        radius,
        vec![
            GradientStop::new(0.0, Color::from_rgba8(rgba.0, rgba.1, rgba.2, rgba.3)),
            GradientStop::new(0.55, Color::from_rgba8(rgba.0, rgba.1, rgba.2, rgba.3 / 3)),
            GradientStop::new(1.0, Color::from_rgba8(rgba.0, rgba.1, rgba.2, 0)),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    ) else {
        return;
    };
    let paint = Paint {
        shader: grad,
        anti_alias: true,
        ..Paint::default()
    };
    pixmap.fill_path(
        &circle,
        &paint,
        FillRule::Winding,
        Transform::identity(),
        None,
    );
}

/// Compose 2..=10 album images into a Telegram-style rounded collage grid (`RgbaImage`).
/// Returns `(collage_pixmap, extra_overflow_count)` where `extra_overflow_count` > 0 when >4 items.
pub fn compose_album_collage(
    images: &[Arc<RgbaImage>],
    max_w: f32,
    scale: f32,
) -> AppResult<(Pixmap, usize)> {
    let total = images.len();
    let shown = total.min(4);
    let overflow = total.saturating_sub(4);
    let gap = (4.0 * scale).round().max(2.0);
    let rad = (8.0 * scale).round();
    let w = max_w.round().max(120.0);

    let (h, rects): (f32, Vec<(f32, f32, f32, f32)>) = match shown {
        2 => {
            let tw = ((w - gap) * 0.5).floor();
            let th = (tw * 1.05).round().min((180.0 * scale).round());
            (
                th,
                vec![(0.0, 0.0, tw, th), (tw + gap, 0.0, w - tw - gap, th)],
            )
        }
        3 => {
            let left_w = ((w - gap) * 0.56).floor();
            let right_w = w - left_w - gap;
            let total_h = (w * 0.72).round().min((220.0 * scale).round());
            let rh = ((total_h - gap) * 0.5).floor();
            (
                total_h,
                vec![
                    (0.0, 0.0, left_w, total_h),
                    (left_w + gap, 0.0, right_w, rh),
                    (left_w + gap, rh + gap, right_w, total_h - rh - gap),
                ],
            )
        }
        _ => {
            let tw = ((w - gap) * 0.5).floor();
            let th = (tw * 0.76).round().min((120.0 * scale).round());
            let total_h = th * 2.0 + gap;
            (
                total_h,
                vec![
                    (0.0, 0.0, tw, th),
                    (tw + gap, 0.0, w - tw - gap, th),
                    (0.0, th + gap, tw, th),
                    (tw + gap, th + gap, w - tw - gap, th),
                ],
            )
        }
    };

    let mut out = Pixmap::new(w as u32, h as u32)
        .ok_or_else(|| AppError::Render(format!("invalid album canvas {w}x{h}")))?;

    for (idx, &(rx, ry, rw, rh)) in rects.iter().enumerate() {
        let Some(img) = images.get(idx) else {
            break;
        };
        let dst_w = rw.round().max(1.0) as u32;
        let dst_h = rh.round().max(1.0) as u32;
        let crop = center_aspect_crop(img.width(), img.height(), dst_w, dst_h);
        let resized = resize_rgba(
            img.as_ref(),
            Some(crop),
            dst_w,
            dst_h,
            ResizeAlg::Convolution(FirFilterType::CatmullRom),
        )?;
        if let Some(tile_pm) = straight_rgba_to_pixmap(&resized)
            && let Some(clip) =
                rounded_rect_path(0.0, 0.0, dst_w as f32, dst_h as f32, rad, rad, rad, rad)
            && let Some(mut local) = Pixmap::new(dst_w, dst_h)
            && let Some(mut mask) = Mask::new(dst_w, dst_h)
        {
            mask.fill_path(&clip, FillRule::Winding, true, Transform::identity());
            local.draw_pixmap(
                0,
                0,
                tile_pm.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                Some(&mask),
            );
            if overflow > 0 && idx == 3 {
                let mut scrim = Paint::default();
                scrim.set_color_rgba8(10, 10, 20, 145);
                local.fill_path(
                    &clip,
                    &scrim,
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }
            out.draw_pixmap(
                rx.round() as i32,
                ry.round() as i32,
                local.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
        }
    }

    Ok((out, overflow))
}

fn center_aspect_crop(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> (u32, u32, u32, u32) {
    let sw = src_w.max(1) as f32;
    let sh = src_h.max(1) as f32;
    let target_ar = dst_w.max(1) as f32 / dst_h.max(1) as f32;
    let src_ar = sw / sh;
    if src_ar > target_ar {
        let cw = (sh * target_ar).round().clamp(1.0, sw) as u32;
        let ox = (src_w.saturating_sub(cw)) / 2;
        (ox, 0, cw, src_h.max(1))
    } else {
        let ch = (sw / target_ar).round().clamp(1.0, sh) as u32;
        let oy = (src_h.saturating_sub(ch)) / 2;
        (0, oy, src_w.max(1), ch)
    }
}

/// Draw a circular Play button + 26 deterministic waveform bars for voice messages.
#[allow(clippy::too_many_arguments)]
pub fn draw_voice_waveform(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    scale: f32,
    accent: (u8, u8, u8),
    seed: u64,
) {
    let btn_d = (34.0 * scale).round();
    let btn_r = btn_d * 0.5;
    let bcx = x + btn_r;
    let bcy = y + h * 0.5;

    if let Some(circle) = PathBuilder::from_circle(bcx, bcy, btn_r) {
        let mut paint = Paint::default();
        paint.set_color_rgba8(accent.0, accent.1, accent.2, 235);
        paint.anti_alias = true;
        pixmap.fill_path(
            &circle,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    // Play triangle
    let tr = btn_r * 0.42;
    let mut pb = PathBuilder::new();
    pb.move_to(bcx - tr * 0.55, bcy - tr * 0.88);
    pb.line_to(bcx + tr * 1.05, bcy);
    pb.line_to(bcx - tr * 0.55, bcy + tr * 0.88);
    pb.close();
    if let Some(tri) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color_rgba8(255, 255, 255, 248);
        paint.anti_alias = true;
        pixmap.fill_path(&tri, &paint, FillRule::Winding, Transform::identity(), None);
    }

    let bars_x = x + btn_d + 10.0 * scale;
    let bars_w = (w - btn_d - 14.0 * scale).max(60.0 * scale);
    let bar_count = 26usize;
    let pitch = bars_w / bar_count as f32;
    let bar_w = (pitch * 0.56).max(2.0 * scale);
    let max_bar_h = (22.0 * scale).min(h - 10.0 * scale);
    let min_bar_h = 4.0 * scale;
    let mid_y = y + h * 0.38;

    let mut state = seed ^ 0x9E37_79B9_7F4A_7C15;
    for i in 0..bar_count {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let rnd = ((state >> 32) as u32) as f32 / (u32::MAX as f32);
        let env = ((i as f32 / (bar_count - 1) as f32) * std::f32::consts::PI).sin();
        let bh = (min_bar_h + (max_bar_h - min_bar_h) * (0.28 + 0.72 * rnd * (0.45 + 0.55 * env)))
            .clamp(min_bar_h, max_bar_h);
        let bx = bars_x + i as f32 * pitch;
        let by = mid_y - bh * 0.5;
        if let Some(bar) = rounded_rect_path(
            bx,
            by,
            bar_w,
            bh,
            bar_w * 0.5,
            bar_w * 0.5,
            bar_w * 0.5,
            bar_w * 0.5,
        ) {
            let mut paint = Paint::default();
            if i < 9 {
                paint.set_color_rgba8(accent.0, accent.1, accent.2, 235);
            } else {
                paint.set_color_rgba8(220, 218, 240, 125);
            }
            paint.anti_alias = true;
            pixmap.fill_path(&bar, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }
}

/// Draw circular music equalizer icon badge for Audio cards.
pub fn draw_audio_badge(pixmap: &mut Pixmap, x: f32, y: f32, size: f32, accent: (u8, u8, u8)) {
    let r = size * 0.5;
    let cx = x + r;
    let cy = y + r;
    if let Some(circle) = PathBuilder::from_circle(cx, cy, r) {
        let mut paint = Paint::default();
        paint.set_color_rgba8(accent.0, accent.1, accent.2, 230);
        paint.anti_alias = true;
        pixmap.fill_path(
            &circle,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
    let bar_w = size * 0.11;
    let heights = [size * 0.28, size * 0.48, size * 0.36];
    let offsets = [-size * 0.18, 0.0, size * 0.18];
    let mut paint = Paint::default();
    paint.set_color_rgba8(255, 255, 255, 248);
    paint.anti_alias = true;
    for (h, dx) in heights.into_iter().zip(offsets) {
        if let Some(p) = rounded_rect_path(
            cx + dx - bar_w * 0.5,
            cy - h * 0.5,
            bar_w,
            h,
            bar_w * 0.5,
            bar_w * 0.5,
            bar_w * 0.5,
            bar_w * 0.5,
        ) {
            pixmap.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }
}

/// Draw a stylized dark mini-map card with subtle road grid and center map pin.
#[allow(clippy::too_many_arguments)]
pub fn draw_location_map(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    scale: f32,
    accent: (u8, u8, u8),
) {
    let rad = 10.0 * scale;
    let Some(card) = rounded_rect_path(x, y, w, h, rad, rad, rad, rad) else {
        return;
    };
    if let Some(grad) = LinearGradient::new(
        Point::from_xy(x, y),
        Point::from_xy(x + w, y + h),
        vec![
            GradientStop::new(0.0, Color::from_rgba8(30, 42, 66, 245)),
            GradientStop::new(1.0, Color::from_rgba8(20, 28, 48, 248)),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    ) {
        let paint = Paint {
            shader: grad,
            anti_alias: true,
            ..Paint::default()
        };
        pixmap.fill_path(
            &card,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    // Subtle procedural road grid lines
    let mut grid = Paint::default();
    grid.set_color_rgba8(148, 178, 232, 34);
    grid.anti_alias = true;
    let stroke = Stroke {
        width: (1.5 * scale).max(1.0),
        ..Stroke::default()
    };
    let mut pb = PathBuilder::new();
    for frac in [0.25f32, 0.55, 0.8] {
        pb.move_to(x + 8.0 * scale, y + h * frac);
        pb.line_to(x + w - 8.0 * scale, y + h * frac);
    }
    for frac in [0.2f32, 0.48, 0.76] {
        pb.move_to(x + w * frac, y + 8.0 * scale);
        pb.line_to(x + w * frac, y + h - 8.0 * scale);
    }
    if let Some(lines) = pb.finish() {
        pixmap.stroke_path(&lines, &grid, &stroke, Transform::identity(), None);
    }

    // Glowing pin halo + teardrop pin at center
    let pcx = x + w * 0.5;
    let pcy = y + h * 0.52;
    draw_radial_orb(
        pixmap,
        pcx,
        pcy,
        24.0 * scale,
        (accent.0, accent.1, accent.2, 115),
    );

    let pin_r = 9.0 * scale;
    let head_y = pcy - 7.0 * scale;
    if let Some(head) = PathBuilder::from_circle(pcx, head_y, pin_r) {
        let mut pp = Paint::default();
        pp.set_color_rgba8(accent.0, accent.1, accent.2, 255);
        pp.anti_alias = true;
        pixmap.fill_path(&head, &pp, FillRule::Winding, Transform::identity(), None);
    }
    let mut tail = PathBuilder::new();
    tail.move_to(pcx - pin_r * 0.72, head_y + pin_r * 0.55);
    tail.line_to(pcx, pcy + 9.0 * scale);
    tail.line_to(pcx + pin_r * 0.72, head_y + pin_r * 0.55);
    tail.close();
    if let Some(tp) = tail.finish() {
        let mut pp = Paint::default();
        pp.set_color_rgba8(accent.0, accent.1, accent.2, 255);
        pp.anti_alias = true;
        pixmap.fill_path(&tp, &pp, FillRule::Winding, Transform::identity(), None);
    }
    if let Some(dot) = PathBuilder::from_circle(pcx, head_y, pin_r * 0.38) {
        let mut wp = Paint::default();
        wp.set_color_rgba8(255, 255, 255, 250);
        wp.anti_alias = true;
        pixmap.fill_path(&dot, &wp, FillRule::Winding, Transform::identity(), None);
    }

    let mut rim = Paint::default();
    rim.set_color_rgba8(255, 255, 255, 38);
    rim.anti_alias = true;
    pixmap.stroke_path(
        &card,
        &rim,
        &Stroke {
            width: (1.0 * scale).max(1.0),
            ..Stroke::default()
        },
        Transform::identity(),
        None,
    );
}

/// Draw a document icon badge with folded top-right dog-ear corner.
pub fn draw_document_badge(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    scale: f32,
    accent: (u8, u8, u8),
) {
    let rad = 7.0 * scale;
    if let Some(body) = rounded_rect_path(x, y, w, h, rad, rad, rad, rad) {
        let mut paint = Paint::default();
        paint.set_color_rgba8(accent.0, accent.1, accent.2, 215);
        paint.anti_alias = true;
        pixmap.fill_path(
            &body,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
    let fold = 10.0 * scale;
    let mut pb = PathBuilder::new();
    pb.move_to(x + w - fold, y);
    pb.line_to(x + w, y + fold);
    pb.line_to(x + w - fold, y + fold);
    pb.close();
    if let Some(ear) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color_rgba8(255, 255, 255, 110);
        paint.anti_alias = true;
        pixmap.fill_path(&ear, &paint, FillRule::Winding, Transform::identity(), None);
    }
}

/// Draw a circular VideoNote (either thumbnail clipped to a circle or dark frosted circle with play icon).
#[allow(clippy::too_many_arguments)]
pub fn draw_video_note_circle(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    diameter: f32,
    scale: f32,
    thumb: Option<&RgbaImage>,
    accent: (u8, u8, u8),
) {
    let r = diameter * 0.5;
    let cx = x + r;
    let cy = y + r;
    let sz = diameter.round().max(16.0) as u32;

    let mut drew_thumb = false;
    if let Some(img) = thumb {
        let min_side = img.width().min(img.height()).max(1);
        let ox = (img.width() - min_side) / 2;
        let oy = (img.height() - min_side) / 2;
        if let Ok(resized) = resize_rgba(
            img,
            Some((ox, oy, min_side, min_side)),
            sz,
            sz,
            ResizeAlg::Convolution(FirFilterType::CatmullRom),
        ) && let Some(pm) = straight_rgba_to_pixmap(&resized)
            && let Some(local_circle) = PathBuilder::from_circle(r, r, r)
            && let Some(mut local) = Pixmap::new(sz, sz)
            && let Some(mut mask) = Mask::new(sz, sz)
        {
            mask.fill_path(
                &local_circle,
                FillRule::Winding,
                true,
                Transform::identity(),
            );
            local.draw_pixmap(
                0,
                0,
                pm.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                Some(&mask),
            );
            pixmap.draw_pixmap(
                x.round() as i32,
                y.round() as i32,
                local.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
            drew_thumb = true;
        }
    }

    if !drew_thumb
        && let Some(circle) = PathBuilder::from_circle(cx, cy, r)
        && let Some(grad) = LinearGradient::new(
            Point::from_xy(x, y),
            Point::from_xy(x + diameter, y + diameter),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(52, 46, 84, 240)),
                GradientStop::new(1.0, Color::from_rgba8(24, 22, 44, 248)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        )
    {
        let paint = Paint {
            shader: grad,
            anti_alias: true,
            ..Paint::default()
        };
        pixmap.fill_path(
            &circle,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    // Center translucent play overlay
    if let Some(play_bg) = PathBuilder::from_circle(cx, cy, 18.0 * scale) {
        let mut p = Paint::default();
        p.set_color_rgba8(12, 12, 22, 145);
        p.anti_alias = true;
        pixmap.fill_path(&play_bg, &p, FillRule::Winding, Transform::identity(), None);
    }
    let tr = 8.0 * scale;
    let mut pb = PathBuilder::new();
    pb.move_to(cx - tr * 0.5, cy - tr * 0.85);
    pb.line_to(cx + tr * 1.0, cy);
    pb.line_to(cx - tr * 0.5, cy + tr * 0.85);
    pb.close();
    if let Some(tri) = pb.finish() {
        let mut wp = Paint::default();
        wp.set_color_rgba8(255, 255, 255, 242);
        wp.anti_alias = true;
        pixmap.fill_path(&tri, &wp, FillRule::Winding, Transform::identity(), None);
    }

    // Glass outer rim
    if let Some(ring) = PathBuilder::from_circle(cx, cy, r - 1.0 * scale) {
        let mut rp = Paint::default();
        rp.set_color_rgba8(accent.0, accent.1, accent.2, 180);
        rp.anti_alias = true;
        pixmap.stroke_path(
            &ring,
            &rp,
            &Stroke {
                width: (2.2 * scale).max(1.5),
                ..Stroke::default()
            },
            Transform::identity(),
            None,
        );
    }
}

/// Format duration seconds as `M:SS` or `H:MM:SS`.
pub fn format_media_duration(secs: u32) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Format byte sizes cleanly in Russian (`Б`, `КБ`, `МБ`).
pub fn format_file_size(bytes: u32) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} МБ", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.0} КБ", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} Б")
    }
}
