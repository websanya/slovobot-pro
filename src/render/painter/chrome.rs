use std::collections::HashMap;

use cosmic_text::{
    Attrs, Buffer, Color as CtColor, Family, FontSystem, Metrics, Shaping, SwashCache, Weight, Wrap,
};
use fast_image_resize::{FilterType as FirFilterType, ResizeAlg};
use image::RgbaImage;
use tiny_skia::{
    Color, FillRule, GradientStop, LinearGradient, Mask, Paint, PathBuilder, Pixmap, PixmapPaint,
    Point, SpreadMode, Stroke, Transform,
};

use crate::render::QuoteBubbleStyle;
use crate::render::cards::rounded_rect_path;
use crate::render::encode::{resize_rgba, straight_rgba_to_pixmap};

use super::Rgb;
use super::text::{draw_text_buffer, measure_buffer_width};

const AVATAR_GRADIENTS: [(Rgb, Rgb); 7] = [
    ((255, 132, 94), (212, 82, 70)),
    ((254, 187, 91), (246, 129, 54)),
    ((182, 148, 249), (108, 97, 223)),
    ((154, 209, 100), (70, 186, 67)),
    ((83, 237, 214), (40, 201, 183)),
    ((114, 213, 253), (42, 158, 241)),
    ((255, 138, 174), (214, 105, 237)),
];

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_bubble_chrome(
    pixmap: &mut Pixmap,
    bx: f32,
    by: f32,
    bw: f32,
    bh: f32,
    r_tl: f32,
    r_tr: f32,
    r_br: f32,
    r_bl: f32,
    s: f32,
    style: QuoteBubbleStyle,
) {
    match style {
        QuoteBubbleStyle::Glass => {
            // Layered ambient drop shadow for floating glass depth
            for (dy, spread, alpha) in [(5.0 * s, 2.0 * s, 44u8), (2.5 * s, 0.5 * s, 58u8)] {
                if let Some(sp_path) = rounded_rect_path(
                    bx - spread * 0.5,
                    by + dy,
                    bw + spread,
                    bh,
                    r_tl,
                    r_tr,
                    r_br,
                    r_bl,
                ) {
                    let mut sp = Paint::default();
                    sp.set_color_rgba8(6, 5, 16, alpha);
                    sp.anti_alias = true;
                    pixmap.fill_path(
                        &sp_path,
                        &sp,
                        FillRule::Winding,
                        Transform::identity(),
                        None,
                    );
                }
            }

            if let Some(bubble_path) = rounded_rect_path(bx, by, bw, bh, r_tl, r_tr, r_br, r_bl) {
                // Translucent frosted midnight-glass diagonal gradient
                if let Some(grad) = LinearGradient::new(
                    Point::from_xy(bx, by),
                    Point::from_xy(bx + bw * 0.65, by + bh),
                    vec![
                        GradientStop::new(0.0, Color::from_rgba8(58, 50, 96, 212)),
                        GradientStop::new(0.45, Color::from_rgba8(34, 30, 58, 226)),
                        GradientStop::new(1.0, Color::from_rgba8(22, 19, 40, 236)),
                    ],
                    SpreadMode::Pad,
                    Transform::identity(),
                ) {
                    let bp = Paint {
                        shader: grad,
                        anti_alias: true,
                        ..Paint::default()
                    };
                    pixmap.fill_path(
                        &bubble_path,
                        &bp,
                        FillRule::Winding,
                        Transform::identity(),
                        None,
                    );
                }

                // Specular top-left glass reflection sheen
                if let Some(sheen) = LinearGradient::new(
                    Point::from_xy(bx, by),
                    Point::from_xy(bx + bw * 0.42, by + bh * 0.52),
                    vec![
                        GradientStop::new(0.0, Color::from_rgba8(255, 255, 255, 40)),
                        GradientStop::new(0.38, Color::from_rgba8(220, 215, 255, 14)),
                        GradientStop::new(1.0, Color::from_rgba8(255, 255, 255, 0)),
                    ],
                    SpreadMode::Pad,
                    Transform::identity(),
                ) {
                    let sp = Paint {
                        shader: sheen,
                        anti_alias: true,
                        ..Paint::default()
                    };
                    pixmap.fill_path(
                        &bubble_path,
                        &sp,
                        FillRule::Winding,
                        Transform::identity(),
                        None,
                    );
                }

                // Luminous top-lit glass rim stroke
                if let Some(rim_grad) = LinearGradient::new(
                    Point::from_xy(bx, by),
                    Point::from_xy(bx + bw, by + bh),
                    vec![
                        GradientStop::new(0.0, Color::from_rgba8(255, 255, 255, 110)),
                        GradientStop::new(0.45, Color::from_rgba8(210, 200, 255, 42)),
                        GradientStop::new(1.0, Color::from_rgba8(155, 145, 210, 28)),
                    ],
                    SpreadMode::Pad,
                    Transform::identity(),
                ) {
                    let border_paint = Paint {
                        shader: rim_grad,
                        anti_alias: true,
                        ..Paint::default()
                    };
                    let stroke = Stroke {
                        width: (1.15 * s).max(1.0),
                        ..Stroke::default()
                    };
                    pixmap.stroke_path(
                        &bubble_path,
                        &border_paint,
                        &stroke,
                        Transform::identity(),
                        None,
                    );
                }
            }
        }
        QuoteBubbleStyle::Classic => {
            if let Some(shadow_path) =
                rounded_rect_path(bx, by + 2.5 * s, bw, bh, r_tl, r_tr, r_br, r_bl)
            {
                let mut sp = Paint::default();
                sp.set_color_rgba8(0, 0, 0, 64);
                sp.anti_alias = true;
                pixmap.fill_path(
                    &shadow_path,
                    &sp,
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }
            if let Some(bubble_path) = rounded_rect_path(bx, by, bw, bh, r_tl, r_tr, r_br, r_bl) {
                let mut bp = Paint::default();
                bp.set_color_rgba8(31, 36, 51, 252);
                bp.anti_alias = true;
                pixmap.fill_path(
                    &bubble_path,
                    &bp,
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
                let mut border = Paint::default();
                border.set_color_rgba8(255, 255, 255, 18);
                border.anti_alias = true;
                pixmap.stroke_path(
                    &bubble_path,
                    &border,
                    &Stroke {
                        width: (1.0 * s).max(1.0),
                        ..Stroke::default()
                    },
                    Transform::identity(),
                    None,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_avatar(
    pixmap: &mut Pixmap,
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    emoji_pixmap_cache: &mut HashMap<(usize, u32), Option<Pixmap>>,
    x: f32,
    y: f32,
    size: f32,
    sender_id: i64,
    sender_name: &str,
    avatar_rgba: Option<&RgbaImage>,
) {
    let radius = size * 0.5;
    let cx = x + radius;
    let cy = y + radius;
    let Some(circle) = PathBuilder::from_circle(cx, cy, radius) else {
        return;
    };

    if let Some(img) = avatar_rgba {
        let min_side = img.width().min(img.height()).max(1);
        let ox = (img.width() - min_side) / 2;
        let oy = (img.height() - min_side) / 2;
        let sz = size.round().max(1.0) as u32;
        if let Ok(resized) = resize_rgba(
            img,
            Some((ox, oy, min_side, min_side)),
            sz,
            sz,
            ResizeAlg::Convolution(FirFilterType::CatmullRom),
        ) {
            let local_r = (sz as f32) * 0.5;
            if let Some(av_pm) = straight_rgba_to_pixmap(&resized)
                && let Some(local_circle) = PathBuilder::from_circle(local_r, local_r, local_r)
                && let Some(mut local_pm) = Pixmap::new(sz, sz)
                && let Some(mut mask) = Mask::new(sz, sz)
            {
                mask.fill_path(
                    &local_circle,
                    FillRule::Winding,
                    true,
                    Transform::identity(),
                );
                local_pm.draw_pixmap(
                    0,
                    0,
                    av_pm.as_ref(),
                    &PixmapPaint::default(),
                    Transform::identity(),
                    Some(&mask),
                );
                pixmap.draw_pixmap(
                    x.round() as i32,
                    y.round() as i32,
                    local_pm.as_ref(),
                    &PixmapPaint::default(),
                    Transform::identity(),
                    None,
                );
                return;
            }
        }
    }

    let mixed = (sender_id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56;
    let idx = (mixed as usize) % AVATAR_GRADIENTS.len();
    let (top, bot) = AVATAR_GRADIENTS[idx];
    if let Some(grad) = LinearGradient::new(
        Point::from_xy(x, y),
        Point::from_xy(x, y + size),
        vec![
            GradientStop::new(0.0, Color::from_rgba8(top.0, top.1, top.2, 255)),
            GradientStop::new(1.0, Color::from_rgba8(bot.0, bot.1, bot.2, 255)),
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
            &circle,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    let initials = extract_initials(sender_name);
    let fs = size * 0.42;
    let lh = size * 0.56;
    let mut ib = Buffer::new(font_system, Metrics::new(fs, lh));
    ib.set_wrap(Wrap::None);
    ib.set_size(Some(size), Some(lh));
    let attrs = Attrs::new()
        .family(Family::Name("Noto Sans"))
        .weight(Weight::BOLD)
        .color(CtColor::rgba(255, 255, 255, 255));
    ib.set_text(&initials, &attrs, Shaping::Advanced, None);
    ib.shape_until_scroll(font_system, false);

    let iw = measure_buffer_width(&ib);
    let ix = x + (size - iw) * 0.5;
    let iy = y + (size - lh) * 0.5;
    draw_text_buffer(
        pixmap,
        font_system,
        swash_cache,
        &ib,
        ix,
        iy,
        1.0,
        &[],
        emoji_pixmap_cache,
    );
}

fn extract_initials(name: &str) -> String {
    let mut letters = Vec::new();
    for word in name.split_whitespace() {
        if let Some(ch) = word.chars().find(|c| c.is_alphanumeric()) {
            letters.push(ch.to_uppercase().to_string());
            if letters.len() == 2 {
                break;
            }
        }
    }
    if letters.is_empty() {
        "?".to_owned()
    } else {
        letters.join("")
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn fill_rect_rgba(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: u8,
    g: u8,
    b: u8,
    a: u8,
) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    if let Some(rect) = tiny_skia::Rect::from_xywh(x, y, w, h) {
        let mut paint = Paint::default();
        paint.set_color_rgba8(r, g, b, a);
        pixmap.fill_rect(rect, &paint, Transform::identity(), None);
    }
}
