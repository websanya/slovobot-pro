use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use cosmic_text::{
    Attrs, Buffer, Color as CtColor, Family, FontSystem, Metrics, Shaping, Style, SwashCache,
    SwashContent, Weight, Wrap,
};
use fast_image_resize::{FilterType as FirFilterType, ResizeAlg};
use image::RgbaImage;
use tiny_skia::{
    Color, FillRule, GradientStop, LinearGradient, Mask, Paint, Path, PathBuilder, Pixmap,
    PixmapPaint, Point, SpreadMode, Stroke, Transform,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::error::{AppError, AppResult};
use crate::features::text::is_emoji_grapheme;
use crate::render::encode::{
    div_255, pixmap_to_straight_rgba, resize_rgba, straight_rgba_to_pixmap,
};
use crate::render::smart_crop::focal_crop_rect;
use crate::render::{QuoteBubbleInput, QuoteEntity, QuoteEntityKind, QuoteRenderJob};

type Rgb = (u8, u8, u8);

const AUTHOR_PALETTE: [Rgb; 7] = [
    (255, 122, 122), // coral
    (255, 169, 92),  // amber
    (184, 148, 255), // lavender
    (92, 225, 150),  // mint
    (92, 200, 255),  // sky
    (255, 122, 198), // pink
    (255, 213, 92),  // gold
];

const AVATAR_GRADIENTS: [(Rgb, Rgb); 7] = [
    ((255, 132, 94), (212, 82, 70)),
    ((254, 187, 91), (246, 129, 54)),
    ((182, 148, 249), (108, 97, 223)),
    ((154, 209, 100), (70, 186, 67)),
    ((83, 237, 214), (40, 201, 183)),
    ((114, 213, 253), (42, 158, 241)),
    ((255, 138, 174), (214, 105, 237)),
];

// Style bit flags packed into cosmic-text Attrs::metadata lower 12 bits
const STYLE_BOLD: usize = 1 << 0;
const STYLE_ITALIC: usize = 1 << 1;
const STYLE_UNDERLINE: usize = 1 << 2;
const STYLE_STRIKE: usize = 1 << 3;
const STYLE_CODE: usize = 1 << 4;
const STYLE_PRE: usize = 1 << 5;
const STYLE_LINK: usize = 1 << 6;
const STYLE_SPOILER: usize = 1 << 7;
const STYLE_QUOTE: usize = 1 << 8;

const INLINE_ASSET_SHIFT: usize = 12;

fn pack_metadata(style: usize, inline_asset_idx: usize) -> usize {
    (style & ((1 << INLINE_ASSET_SHIFT) - 1)) | (inline_asset_idx << INLINE_ASSET_SHIFT)
}

fn unpack_metadata(meta: usize) -> (usize, usize) {
    let style = meta & ((1 << INLINE_ASSET_SHIFT) - 1);
    let idx = meta >> INLINE_ASSET_SHIFT;
    (style, idx)
}

pub fn author_color_rgb(sender_id: i64) -> (u8, u8, u8) {
    let mixed = (sender_id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56;
    let idx = (mixed as usize) % AUTHOR_PALETTE.len();
    AUTHOR_PALETTE[idx]
}

struct RenderWorker {
    font_system: FontSystem,
    swash_cache: SwashCache,
    renders: u32,
}

static CURATED_FONT_BYTES: OnceLock<Option<Vec<Vec<u8>>>> = OnceLock::new();
static WORKER_POOL: OnceLock<Mutex<Vec<RenderWorker>>> = OnceLock::new();

fn create_font_system() -> FontSystem {
    let curated = CURATED_FONT_BYTES.get_or_init(|| {
        let dir = std::env::var_os("FONT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/usr/share/fonts/slovobot"));
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return None;
        };
        let mut blobs = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("ttf") || e.eq_ignore_ascii_case("otf"))
                && let Ok(bytes) = std::fs::read(&path)
            {
                blobs.push(bytes);
            }
        }
        if blobs.is_empty() { None } else { Some(blobs) }
    });

    if let Some(blobs) = curated {
        let mut db = cosmic_text::fontdb::Database::new();
        for blob in blobs {
            db.load_font_data(blob.clone());
        }
        db.set_sans_serif_family("Noto Sans");
        db.set_monospace_family("DejaVu Sans Mono");
        FontSystem::new_with_locale_and_db("ru-RU".to_owned(), db)
    } else {
        FontSystem::new()
    }
}

struct WorkerLease(Option<RenderWorker>);

impl WorkerLease {
    fn acquire() -> Self {
        let pool = WORKER_POOL.get_or_init(|| Mutex::new(Vec::new()));
        let existing = pool.lock().unwrap_or_else(|p| p.into_inner()).pop();
        let mut worker = existing.unwrap_or_else(|| RenderWorker {
            font_system: create_font_system(),
            swash_cache: SwashCache::new(),
            renders: 0,
        });
        worker.renders = worker.renders.saturating_add(1);
        if worker.renders > 500 {
            worker.swash_cache = SwashCache::new();
            worker.renders = 1;
        }
        Self(Some(worker))
    }

    fn parts_mut(&mut self) -> (&mut FontSystem, &mut SwashCache) {
        let w = self.0.as_mut().expect("worker present while leased");
        (&mut w.font_system, &mut w.swash_cache)
    }
}

impl Drop for WorkerLease {
    fn drop(&mut self) {
        if let Some(worker) = self.0.take() {
            let pool = WORKER_POOL.get_or_init(|| Mutex::new(Vec::new()));
            let mut guard = pool.lock().unwrap_or_else(|p| p.into_inner());
            if guard.len() < 8 {
                guard.push(worker);
            }
        }
    }
}

struct PreparedBubble<'a> {
    input: &'a QuoteBubbleInput,
    is_last_in_group: bool,
    header_buf: Option<Buffer>,
    badge_buf: Option<Buffer>,
    badge_w: f32,
    reply_author_buf: Option<Buffer>,
    reply_text_buf: Option<Buffer>,
    reply_h: f32,
    media_img: Option<RgbaImage>,
    media_h: f32,
    body_buf: Option<Buffer>,
    body_h: f32,
    inline_assets: Vec<Arc<RgbaImage>>,
    bubble_w: f32,
    bubble_h: f32,
    y_offset: f32,
}

pub fn paint_quote(job: &QuoteRenderJob) -> AppResult<RgbaImage> {
    let s = job.scale.clamp(1.0, 4.0);
    let mut lease = WorkerLease::acquire();
    let (font_system, swash_cache) = lease.parts_mut();

    // Logical layout dimensions scaled cleanly up-front
    let canvas_pad = (14.0 * s).round();
    let avatar_size = (42.0 * s).round();
    let avatar_gap = (10.0 * s).round();
    let bubble_pad_x = (14.0 * s).round();
    let bubble_pad_y = (10.0 * s).round();
    let max_bubble_w = (360.0 * s).round();
    let min_bubble_w = (128.0 * s).round();
    let max_content_w = max_bubble_w - 2.0 * bubble_pad_x;
    let group_gap_same = (5.0 * s).round();
    let group_gap_diff = (12.0 * s).round();

    let header_font_size = 14.5 * s;
    let header_line_h = 20.0 * s;
    let badge_font_size = 11.5 * s;
    let badge_line_h = 16.0 * s;
    let body_font_size = 15.0 * s;
    let body_line_h = 21.5 * s; // >= 1.43x so inline Twemoji never clips vertically
    let reply_font_size = 13.0 * s;
    let reply_line_h = 17.5 * s;

    let mut prepared: Vec<PreparedBubble<'_>> = Vec::with_capacity(job.messages.len());
    let mut cur_y = canvas_pad;

    for (idx, msg) in job.messages.iter().enumerate() {
        let is_first = idx == 0 || job.messages[idx - 1].sender_id != msg.sender_id;
        let is_last =
            idx + 1 == job.messages.len() || job.messages[idx + 1].sender_id != msg.sender_id;

        if idx > 0 {
            cur_y += if is_first {
                group_gap_diff
            } else {
                group_gap_same
            };
        }

        let mut inline_assets: Vec<Arc<RgbaImage>> = Vec::new();
        let mut content_w = 0.0f32;
        let mut content_h = 0.0f32;

        // 1. Author header + optional role badge
        let (header_buf, badge_buf, badge_w) = if is_first {
            let (badge_buf, bw) = if job.show_role_badge {
                if let Some(badge) = msg.role_badge.as_deref().filter(|b| !b.trim().is_empty()) {
                    let mut b =
                        Buffer::new(font_system, Metrics::new(badge_font_size, badge_line_h));
                    b.set_wrap(Wrap::None);
                    b.set_size(Some(max_content_w * 0.45), Some(badge_line_h));
                    let attrs = Attrs::new()
                        .family(Family::Name("Noto Sans"))
                        .weight(Weight::MEDIUM)
                        .color(CtColor::rgba(202, 194, 224, 235));
                    b.set_text(badge.trim(), &attrs, Shaping::Advanced, None);
                    b.shape_until_scroll(font_system, false);
                    let w = measure_buffer_width(&b) + 12.0 * s;
                    (Some(b), w)
                } else {
                    (None, 0.0)
                }
            } else {
                (None, 0.0)
            };

            let (ar, ag, ab) = author_color_rgb(msg.sender_id);
            let mut hb = Buffer::new(font_system, Metrics::new(header_font_size, header_line_h));
            hb.set_wrap(Wrap::None);
            let max_name_w =
                (max_content_w - bw - if bw > 0.0 { 10.0 * s } else { 0.0 }).max(40.0 * s);
            hb.set_size(Some(max_name_w), Some(header_line_h * 1.2));
            let name_spans = build_plain_emoji_spans(
                &msg.sender_name,
                STYLE_BOLD,
                CtColor::rgba(ar, ag, ab, 255),
                &job.twemoji_map,
                &mut inline_assets,
            );
            let rich_refs: Vec<(&str, Attrs<'_>)> = name_spans
                .iter()
                .map(|(txt, style, color, asset_idx)| {
                    (txt.as_str(), attrs_from_style(*style, *color, *asset_idx))
                })
                .collect();
            let default_attrs = Attrs::new()
                .family(Family::Name("Noto Sans"))
                .weight(Weight::SEMIBOLD)
                .color(CtColor::rgba(ar, ag, ab, 255));
            hb.set_rich_text(rich_refs, &default_attrs, Shaping::Advanced, None);
            hb.shape_until_scroll(font_system, false);
            let nw = measure_buffer_width(&hb);
            let row_w = nw + if bw > 0.0 { 10.0 * s + bw } else { 0.0 };
            content_w = content_w.max(row_w);
            content_h += header_line_h + 3.0 * s;
            (Some(hb), badge_buf, bw)
        } else {
            (None, None, 0.0)
        };

        // 2. Reply preview bar (/q r)
        let (reply_author_buf, reply_text_buf, reply_h) = if let Some(ref rep) = msg.reply {
            let (rr, rg, rb) = author_color_rgb(rep.author_id);
            let avail_w = (max_content_w - 16.0 * s).max(60.0 * s);

            let mut ra = Buffer::new(font_system, Metrics::new(reply_font_size, reply_line_h));
            ra.set_wrap(Wrap::None);
            ra.set_size(Some(avail_w), Some(reply_line_h));
            let ra_attrs = Attrs::new()
                .family(Family::Name("Noto Sans"))
                .weight(Weight::SEMIBOLD)
                .color(CtColor::rgba(rr, rg, rb, 255));
            ra.set_text(&rep.author_name, &ra_attrs, Shaping::Advanced, None);
            ra.shape_until_scroll(font_system, false);

            let snippet = truncate_single_line(&rep.snippet, 48);
            let mut rt = Buffer::new(font_system, Metrics::new(reply_font_size, reply_line_h));
            rt.set_wrap(Wrap::None);
            rt.set_size(Some(avail_w), Some(reply_line_h * 1.2));
            let rt_color = CtColor::rgba(196, 192, 212, 235);
            let rt_spans = build_plain_emoji_spans(
                &snippet,
                0,
                rt_color,
                &job.twemoji_map,
                &mut inline_assets,
            );
            let rt_refs: Vec<(&str, Attrs<'_>)> = rt_spans
                .iter()
                .map(|(txt, style, color, asset_idx)| {
                    (txt.as_str(), attrs_from_style(*style, *color, *asset_idx))
                })
                .collect();
            let rt_attrs = Attrs::new()
                .family(Family::Name("Noto Sans"))
                .color(rt_color);
            rt.set_rich_text(rt_refs, &rt_attrs, Shaping::Advanced, None);
            rt.shape_until_scroll(font_system, false);

            let rw = measure_buffer_width(&ra).max(measure_buffer_width(&rt)) + 20.0 * s;
            let rh = reply_line_h * 2.0 + 10.0 * s;
            content_w = content_w.max(rw.min(max_content_w));
            content_h += rh + 6.0 * s;
            (Some(ra), Some(rt), rh)
        } else {
            (None, None, 0.0)
        };

        // 3. Embedded media (/q m) + optional zero-copy smart focal crop (/q c) via SIMD resize
        let (media_img, _media_w, media_h) = if let Some(ref raw_media) = msg.media_rgba {
            let crop_rect = if job.smart_crop {
                Some(focal_crop_rect(raw_media, 2.2))
            } else {
                None
            };
            let (src_w, src_h) = match crop_rect {
                Some((_, _, cw, ch)) => (cw, ch),
                None => (raw_media.width(), raw_media.height()),
            };
            let max_mw = max_content_w;
            let max_mh = if job.smart_crop { 150.0 * s } else { 240.0 * s };
            let scale_f = (max_mw / src_w.max(1) as f32)
                .min(max_mh / src_h.max(1) as f32)
                .min(1.0);
            let mw = ((src_w as f32 * scale_f).round() as u32).max(1);
            let mh = ((src_h as f32 * scale_f).round() as u32).max(1);
            let resized = resize_rgba(
                raw_media,
                crop_rect,
                mw,
                mh,
                ResizeAlg::Convolution(FirFilterType::CatmullRom),
            )?;
            content_w = content_w.max(mw as f32);
            content_h += mh as f32
                + if !msg.text.is_empty() {
                    8.0 * s
                } else {
                    2.0 * s
                };
            (Some(resized), mw as f32, mh as f32)
        } else {
            (None, 0.0, 0.0)
        };

        // 4. Rich message body with UTF-16 Telegram entities + inline Twemoji/CustomEmoji
        let (body_buf, body_h) = if !msg.text.is_empty() {
            let spans = build_rich_spans(
                &msg.text,
                &msg.entities,
                &job.twemoji_map,
                &msg.custom_emojis,
                &mut inline_assets,
            );
            let mut bb = Buffer::new(font_system, Metrics::new(body_font_size, body_line_h));
            bb.set_wrap(Wrap::WordOrGlyph);
            bb.set_size(Some(max_content_w), None);
            let default_attrs = Attrs::new()
                .family(Family::Name("Noto Sans"))
                .color(CtColor::rgba(244, 244, 250, 255));
            let rich_refs: Vec<(&str, Attrs<'_>)> = spans
                .iter()
                .map(|(txt, style, color, asset_idx)| {
                    (txt.as_str(), attrs_from_style(*style, *color, *asset_idx))
                })
                .collect();
            bb.set_rich_text(rich_refs, &default_attrs, Shaping::Advanced, None);
            bb.shape_until_scroll(font_system, false);

            let bw = measure_buffer_width(&bb);
            let lines = bb.layout_runs().count().max(1);
            let bh = lines as f32 * body_line_h;
            content_w = content_w.max(bw);
            content_h += bh;
            (Some(bb), bh)
        } else {
            (None, 0.0)
        };

        let bubble_w = (content_w + 2.0 * bubble_pad_x).clamp(min_bubble_w, max_bubble_w);
        let bubble_h = (content_h + 2.0 * bubble_pad_y).max(avatar_size);

        prepared.push(PreparedBubble {
            input: msg,
            is_last_in_group: is_last,
            header_buf,
            badge_buf,
            badge_w,
            reply_author_buf,
            reply_text_buf,
            reply_h,
            media_img,
            media_h,
            body_buf,
            body_h,
            inline_assets,
            bubble_w,
            bubble_h,
            y_offset: cur_y,
        });

        cur_y += bubble_h;
    }

    let max_bw = prepared
        .iter()
        .map(|b| b.bubble_w)
        .fold(min_bubble_w, f32::max);
    let total_w = (canvas_pad * 2.0 + avatar_size + avatar_gap + max_bw).ceil() as u32;
    let total_h = (cur_y + canvas_pad).ceil() as u32;

    const MAX_CANVAS_HEIGHT: u32 = 8192;
    const MAX_CANVAS_PIXELS: u64 = 16_000_000;
    if total_h > MAX_CANVAS_HEIGHT || u64::from(total_w) * u64::from(total_h) > MAX_CANVAS_PIXELS {
        return Err(AppError::Render(format!(
            "quote canvas too large ({total_w}x{total_h}); reduce message count or scale"
        )));
    }

    let mut pixmap = Pixmap::new(total_w.max(1), total_h.max(1))
        .ok_or_else(|| AppError::Render(format!("invalid pixmap size {total_w}x{total_h}")))?;

    let bubble_x = canvas_pad + avatar_size + avatar_gap;
    let mut emoji_pixmap_cache: HashMap<(usize, u32), Option<Pixmap>> = HashMap::new();

    for pb in &prepared {
        let bx = bubble_x;
        let by = pb.y_offset;
        let bw = pb.bubble_w;
        let bh = pb.bubble_h;

        // 1. Soft drop shadow
        let r_tl = 16.0 * s;
        let r_tr = 16.0 * s;
        let r_br = 16.0 * s;
        let r_bl = if pb.is_last_in_group {
            5.0 * s
        } else {
            14.0 * s
        };

        if let Some(shadow_path) =
            rounded_rect_path(bx, by + 3.0 * s, bw, bh, r_tl, r_tr, r_br, r_bl)
        {
            let mut sp = Paint::default();
            sp.set_color_rgba8(0, 0, 0, 72);
            sp.anti_alias = true;
            pixmap.fill_path(
                &shadow_path,
                &sp,
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }

        // 2. Dark glass bubble gradient + crisp highlight hairline
        if let Some(bubble_path) = rounded_rect_path(bx, by, bw, bh, r_tl, r_tr, r_br, r_bl) {
            if let Some(grad) = LinearGradient::new(
                Point::from_xy(bx, by),
                Point::from_xy(bx, by + bh),
                vec![
                    GradientStop::new(0.0, Color::from_rgba8(42, 36, 62, 242)),
                    GradientStop::new(1.0, Color::from_rgba8(27, 23, 42, 246)),
                ],
                SpreadMode::Pad,
                Transform::identity(),
            ) {
                let mut bp = Paint {
                    shader: grad,
                    anti_alias: true,
                    ..Paint::default()
                };
                bp.anti_alias = true;
                pixmap.fill_path(
                    &bubble_path,
                    &bp,
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }

            let mut border_paint = Paint::default();
            border_paint.set_color_rgba8(255, 255, 255, 28);
            border_paint.anti_alias = true;
            let stroke = Stroke {
                width: (1.0 * s).max(1.0),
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

        // 3. Bottom-aligned circular avatar on the last bubble of each author group
        if pb.is_last_in_group {
            let ax = canvas_pad;
            let ay = by + bh - avatar_size;
            draw_avatar(
                &mut pixmap,
                font_system,
                swash_cache,
                &mut emoji_pixmap_cache,
                ax,
                ay,
                avatar_size,
                pb.input.sender_id,
                &pb.input.sender_name,
                pb.input.avatar_rgba.as_deref(),
            );
        }

        // 4. Inner bubble content cursor
        let cx = bx + bubble_pad_x;
        let mut cy = by + bubble_pad_y;

        // 4a. Author header & role badge pill
        if let Some(ref hb) = pb.header_buf {
            draw_text_buffer(
                &mut pixmap,
                font_system,
                swash_cache,
                hb,
                cx,
                cy,
                s,
                &pb.inline_assets,
                &mut emoji_pixmap_cache,
            );

            if let Some(ref badge_b) = pb.badge_buf {
                let pill_w = pb.badge_w;
                let pill_h = badge_line_h + 4.0 * s;
                let pill_x = bx + bw - bubble_pad_x - pill_w;
                let pill_y = cy + (header_line_h - pill_h) * 0.5;
                if let Some(pill_path) = rounded_rect_path(
                    pill_x,
                    pill_y,
                    pill_w,
                    pill_h,
                    pill_h * 0.5,
                    pill_h * 0.5,
                    pill_h * 0.5,
                    pill_h * 0.5,
                ) {
                    let mut pp = Paint::default();
                    pp.set_color_rgba8(255, 255, 255, 24);
                    pp.anti_alias = true;
                    pixmap.fill_path(
                        &pill_path,
                        &pp,
                        FillRule::Winding,
                        Transform::identity(),
                        None,
                    );
                }
                draw_text_buffer(
                    &mut pixmap,
                    font_system,
                    swash_cache,
                    badge_b,
                    pill_x + 6.0 * s,
                    pill_y + 2.0 * s,
                    s,
                    &[],
                    &mut emoji_pixmap_cache,
                );
            }

            cy += header_line_h + 3.0 * s;
        }

        // 4b. Reply preview bar
        if let (Some(rep), Some(ra), Some(rt)) = (
            pb.input.reply.as_ref(),
            pb.reply_author_buf.as_ref(),
            pb.reply_text_buf.as_ref(),
        ) {
            let (rr, rg, rb) = author_color_rgb(rep.author_id);
            let box_w = bw - 2.0 * bubble_pad_x;
            let box_h = pb.reply_h;
            let rad = 7.0 * s;
            if let Some(rbox) = rounded_rect_path(cx, cy, box_w, box_h, rad, rad, rad, rad) {
                let mut rp = Paint::default();
                rp.set_color_rgba8(rr, rg, rb, 26);
                rp.anti_alias = true;
                pixmap.fill_path(&rbox, &rp, FillRule::Winding, Transform::identity(), None);
            }
            if let Some(bar) = rounded_rect_path(cx, cy, 3.5 * s, box_h, 2.0 * s, 0.0, 0.0, 2.0 * s)
            {
                let mut bp = Paint::default();
                bp.set_color_rgba8(rr, rg, rb, 235);
                bp.anti_alias = true;
                pixmap.fill_path(&bar, &bp, FillRule::Winding, Transform::identity(), None);
            }
            draw_text_buffer(
                &mut pixmap,
                font_system,
                swash_cache,
                ra,
                cx + 10.0 * s,
                cy + 4.0 * s,
                s,
                &[],
                &mut emoji_pixmap_cache,
            );
            draw_text_buffer(
                &mut pixmap,
                font_system,
                swash_cache,
                rt,
                cx + 10.0 * s,
                cy + 4.0 * s + reply_line_h,
                s,
                &pb.inline_assets,
                &mut emoji_pixmap_cache,
            );
            cy += box_h + 6.0 * s;
        }

        // 4c. Embedded media (/q m) — clip onto a local-sized surface instead of a full-canvas Mask
        if let Some(ref media_rgba) = pb.media_img {
            if let Some(media_pm) = straight_rgba_to_pixmap(media_rgba) {
                let rad = 10.0 * s;
                let mw = media_pm.width();
                let mh = media_pm.height();
                if let Some(clip_path) =
                    rounded_rect_path(0.0, 0.0, mw as f32, mh as f32, rad, rad, rad, rad)
                    && let Some(mut local_pm) = Pixmap::new(mw, mh)
                    && let Some(mut mask) = Mask::new(mw, mh)
                {
                    mask.fill_path(&clip_path, FillRule::Winding, true, Transform::identity());
                    local_pm.draw_pixmap(
                        0,
                        0,
                        media_pm.as_ref(),
                        &PixmapPaint::default(),
                        Transform::identity(),
                        Some(&mask),
                    );
                    pixmap.draw_pixmap(
                        cx.round() as i32,
                        cy.round() as i32,
                        local_pm.as_ref(),
                        &PixmapPaint::default(),
                        Transform::identity(),
                        None,
                    );
                }
            }
            cy += pb.media_h
                + if pb.body_buf.is_some() {
                    8.0 * s
                } else {
                    2.0 * s
                };
        }

        // 4d. Message body (3-pass rich text + inline Twemoji & CustomEmoji)
        if let Some(ref bb) = pb.body_buf {
            let _ = pb.body_h;
            draw_text_buffer(
                &mut pixmap,
                font_system,
                swash_cache,
                bb,
                cx,
                cy,
                s,
                &pb.inline_assets,
                &mut emoji_pixmap_cache,
            );
        }
    }

    drop(lease);

    Ok(pixmap_to_straight_rgba(&pixmap))
}

#[allow(clippy::too_many_arguments)]
fn draw_avatar(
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
        // Zero-copy center-square crop + SIMD resize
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

    // Deterministic gradient circle + initials fallback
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

/// 3-pass text renderer over `cosmic_text::Buffer::layout_runs()`:
/// 1. Underlays (`CODE` pills, `PRE` blocks, `QUOTE` left border)
/// 2. Glyphs (`SwashContent::Mask` / `Color`) + inline Twemoji/CustomEmoji PNGs + underline/strikethrough
/// 3. Overlays (`SPOILER` translucent stippled mask)
#[allow(clippy::too_many_arguments)]
fn draw_text_buffer(
    pixmap: &mut Pixmap,
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    buffer: &Buffer,
    origin_x: f32,
    origin_y: f32,
    scale: f32,
    inline_assets: &[Arc<RgbaImage>],
    emoji_pixmap_cache: &mut HashMap<(usize, u32), Option<Pixmap>>,
) {
    // Merge contiguous code/pre/spoiler glyph boxes per line so pills have seamless rounded edges
    let mut code_spans: Vec<(f32, f32, f32, f32)> = Vec::new();
    let mut quote_lines: Vec<(f32, f32)> = Vec::new();
    let mut spoiler_spans: Vec<(f32, f32, f32, f32)> = Vec::new();

    for run in buffer.layout_runs() {
        let line_top = origin_y + run.line_top;
        let line_h = run.line_height;
        let mut active_code: Option<(f32, f32)> = None;
        let mut active_spoiler: Option<(f32, f32)> = None;
        let mut line_has_quote = false;

        for glyph in run.glyphs {
            let (style, _) = unpack_metadata(glyph.metadata);
            let gx0 = origin_x + glyph.x;
            let gx1 = gx0 + glyph.w.max(2.0 * scale);

            if style & (STYLE_CODE | STYLE_PRE) != 0 {
                match &mut active_code {
                    Some((_, end)) if gx0 <= *end + 2.0 * scale => *end = end.max(gx1),
                    Some((start, end)) => {
                        code_spans.push((*start, line_top, *end - *start, line_h));
                        active_code = Some((gx0, gx1));
                    }
                    None => active_code = Some((gx0, gx1)),
                }
            } else if let Some((start, end)) = active_code.take() {
                code_spans.push((start, line_top, end - start, line_h));
            }

            if style & STYLE_SPOILER != 0 {
                match &mut active_spoiler {
                    Some((_, end)) if gx0 <= *end + 2.0 * scale => *end = end.max(gx1),
                    Some((start, end)) => {
                        spoiler_spans.push((*start, line_top, *end - *start, line_h));
                        active_spoiler = Some((gx0, gx1));
                    }
                    None => active_spoiler = Some((gx0, gx1)),
                }
            } else if let Some((start, end)) = active_spoiler.take() {
                spoiler_spans.push((start, line_top, end - start, line_h));
            }

            if style & STYLE_QUOTE != 0 {
                line_has_quote = true;
            }
        }
        if let Some((start, end)) = active_code {
            code_spans.push((start, line_top, end - start, line_h));
        }
        if let Some((start, end)) = active_spoiler {
            spoiler_spans.push((start, line_top, end - start, line_h));
        }
        if line_has_quote {
            quote_lines.push((line_top, line_h));
        }
    }

    // Pass 1: underlays (seamless merged pills)
    for (gx, gy, gw, gh) in code_spans {
        if let Some(p) = rounded_rect_path(
            gx - 3.0 * scale,
            gy + 1.0 * scale,
            gw + 6.0 * scale,
            (gh - 2.0 * scale).max(2.0),
            5.0 * scale,
            5.0 * scale,
            5.0 * scale,
            5.0 * scale,
        ) {
            let mut paint = Paint::default();
            paint.set_color_rgba8(12, 10, 20, 165);
            paint.anti_alias = true;
            pixmap.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }
    for (gy, gh) in quote_lines {
        if let Some(p) = rounded_rect_path(
            origin_x - 4.0 * scale,
            gy,
            2.5 * scale,
            gh,
            1.0 * scale,
            1.0 * scale,
            1.0 * scale,
            1.0 * scale,
        ) {
            let mut paint = Paint::default();
            paint.set_color_rgba8(148, 130, 255, 200);
            pixmap.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }

    // Pass 2: glyphs, inline emojis, underline & strikethrough
    for run in buffer.layout_runs() {
        let baseline_y = origin_y + run.line_y;
        let line_top = origin_y + run.line_top;
        let line_h = run.line_height;

        for glyph in run.glyphs {
            let (style, inline_idx) = unpack_metadata(glyph.metadata);
            let gx = origin_x + glyph.x;

            if inline_idx > 0
                && let Some(emoji_img) = inline_assets.get(inline_idx - 1)
            {
                let target_sz = (glyph.font_size * 1.12).round().max(8.0) as u32;
                let asset_ptr = Arc::as_ptr(emoji_img) as usize;
                let cached_pm = emoji_pixmap_cache
                    .entry((asset_ptr, target_sz))
                    .or_insert_with(|| {
                        let resized = resize_rgba(
                            emoji_img.as_ref(),
                            None,
                            target_sz,
                            target_sz,
                            ResizeAlg::Convolution(FirFilterType::CatmullRom),
                        )
                        .ok()?;
                        straight_rgba_to_pixmap(&resized)
                    });
                if let Some(epm) = cached_pm.as_ref() {
                    let ex = (gx + (glyph.w - target_sz as f32) * 0.5).round() as i32;
                    let ey = (line_top + (line_h - target_sz as f32) * 0.5).round() as i32;
                    pixmap.draw_pixmap(
                        ex,
                        ey,
                        epm.as_ref(),
                        &PixmapPaint::default(),
                        Transform::identity(),
                        None,
                    );
                }
                continue;
            }

            let physical = glyph.physical((origin_x, baseline_y), 1.0);
            let color = glyph.color_opt.unwrap_or(CtColor::rgba(244, 244, 250, 255));

            if let Some(img) = swash_cache.get_image(font_system, physical.cache_key) {
                let dst_x = physical.x + img.placement.left;
                let dst_y = physical.y - img.placement.top;
                let gw = img.placement.width as i32;
                let gh = img.placement.height as i32;
                if gw > 0 && gh > 0 {
                    match img.content {
                        SwashContent::Mask => {
                            blend_mask_glyph(
                                pixmap,
                                &img.data,
                                dst_x,
                                dst_y,
                                gw,
                                gh,
                                color.r(),
                                color.g(),
                                color.b(),
                                color.a(),
                            );
                        }
                        SwashContent::Color => {
                            blend_color_glyph(pixmap, &img.data, dst_x, dst_y, gw, gh);
                        }
                        SwashContent::SubpixelMask => {
                            // Collapse 3-channel RGB mask to average coverage
                            let mono: Vec<u8> = img
                                .data
                                .as_chunks::<3>()
                                .0
                                .iter()
                                .map(|c| {
                                    ((u16::from(c[0]) + u16::from(c[1]) + u16::from(c[2])) / 3)
                                        as u8
                                })
                                .collect();
                            blend_mask_glyph(
                                pixmap,
                                &mono,
                                dst_x,
                                dst_y,
                                gw,
                                gh,
                                color.r(),
                                color.g(),
                                color.b(),
                                color.a(),
                            );
                        }
                    }
                }
            }

            // Explicit underline & strikethrough strokes (cosmic-text LayoutGlyph doesn't rasterize decorations)
            if style & STYLE_UNDERLINE != 0 {
                let uy = baseline_y + 2.0 * scale;
                fill_rect_rgba(
                    pixmap,
                    gx,
                    uy,
                    glyph.w,
                    (1.2 * scale).max(1.0),
                    color.r(),
                    color.g(),
                    color.b(),
                    color.a(),
                );
            }
            if style & STYLE_STRIKE != 0 {
                let sy = baseline_y - glyph.font_size * 0.30;
                fill_rect_rgba(
                    pixmap,
                    gx,
                    sy,
                    glyph.w,
                    (1.2 * scale).max(1.0),
                    color.r(),
                    color.g(),
                    color.b(),
                    color.a(),
                );
            }
        }
    }

    // Pass 3: spoiler veil (seamless rounded pill)
    for (gx, gy, gw, gh) in spoiler_spans {
        if let Some(p) = rounded_rect_path(
            gx - 2.0 * scale,
            gy + 1.0 * scale,
            gw + 4.0 * scale,
            (gh - 2.0 * scale).max(2.0),
            4.0 * scale,
            4.0 * scale,
            4.0 * scale,
            4.0 * scale,
        ) {
            let mut paint = Paint::default();
            paint.set_color_rgba8(115, 110, 138, 225);
            paint.anti_alias = true;
            pixmap.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn blend_mask_glyph(
    pixmap: &mut Pixmap,
    mask: &[u8],
    dst_x: i32,
    dst_y: i32,
    gw: i32,
    gh: i32,
    r: u8,
    g: u8,
    b: u8,
    a: u8,
) {
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let data = pixmap.data_mut();
    let a_u32 = u32::from(a);
    let r_u32 = u32::from(r);
    let g_u32 = u32::from(g);
    let b_u32 = u32::from(b);

    let y_start = (-dst_y).max(0);
    let y_end = gh.min(ph - dst_y);
    let x_start = (-dst_x).max(0);
    let x_end = gw.min(pw - dst_x);
    if y_start >= y_end || x_start >= x_end {
        return;
    }

    for sy in y_start..y_end {
        let py = dst_y + sy;
        let mask_row = (sy * gw) as usize;
        let pix_row = (py * pw) as usize;
        for sx in x_start..x_end {
            let cov = u32::from(mask[mask_row + sx as usize]);
            if cov == 0 {
                continue;
            }
            let sa = div_255(a_u32 * cov);
            if sa == 0 {
                continue;
            }
            let sr = div_255(r_u32 * sa);
            let sg = div_255(g_u32 * sa);
            let sb = div_255(b_u32 * sa);
            let inv_sa = 255 - sa;

            let off = (pix_row + (dst_x + sx) as usize) * 4;
            data[off] = (sr + div_255(u32::from(data[off]) * inv_sa)).min(255) as u8;
            data[off + 1] = (sg + div_255(u32::from(data[off + 1]) * inv_sa)).min(255) as u8;
            data[off + 2] = (sb + div_255(u32::from(data[off + 2]) * inv_sa)).min(255) as u8;
            data[off + 3] = (sa + div_255(u32::from(data[off + 3]) * inv_sa)).min(255) as u8;
        }
    }
}

fn blend_color_glyph(pixmap: &mut Pixmap, rgba: &[u8], dst_x: i32, dst_y: i32, gw: i32, gh: i32) {
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let data = pixmap.data_mut();

    let y_start = (-dst_y).max(0);
    let y_end = gh.min(ph - dst_y);
    let x_start = (-dst_x).max(0);
    let x_end = gw.min(pw - dst_x);
    if y_start >= y_end || x_start >= x_end {
        return;
    }

    for sy in y_start..y_end {
        let py = dst_y + sy;
        let src_row = (sy * gw) as usize;
        let pix_row = (py * pw) as usize;
        for sx in x_start..x_end {
            let soff = (src_row + sx as usize) * 4;
            let sa = u32::from(rgba[soff + 3]);
            if sa == 0 {
                continue;
            }
            let sr = div_255(u32::from(rgba[soff]) * sa);
            let sg = div_255(u32::from(rgba[soff + 1]) * sa);
            let sb = div_255(u32::from(rgba[soff + 2]) * sa);
            let inv_sa = 255 - sa;

            let off = (pix_row + (dst_x + sx) as usize) * 4;
            data[off] = (sr + div_255(u32::from(data[off]) * inv_sa)).min(255) as u8;
            data[off + 1] = (sg + div_255(u32::from(data[off + 1]) * inv_sa)).min(255) as u8;
            data[off + 2] = (sb + div_255(u32::from(data[off + 2]) * inv_sa)).min(255) as u8;
            data[off + 3] = (sa + div_255(u32::from(data[off + 3]) * inv_sa)).min(255) as u8;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_rect_rgba(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, r: u8, g: u8, b: u8, a: u8) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    if let Some(rect) = tiny_skia::Rect::from_xywh(x, y, w, h) {
        let mut paint = Paint::default();
        paint.set_color_rgba8(r, g, b, a);
        pixmap.fill_rect(rect, &paint, Transform::identity(), None);
    }
}

fn attrs_from_style(style: usize, color: CtColor, inline_asset_idx: usize) -> Attrs<'static> {
    let family = if style & (STYLE_CODE | STYLE_PRE) != 0 {
        Family::Name("DejaVu Sans Mono")
    } else {
        Family::Name("Noto Sans")
    };
    let weight = if style & STYLE_BOLD != 0 {
        Weight::BOLD
    } else {
        Weight::NORMAL
    };
    let font_style = if style & STYLE_ITALIC != 0 {
        Style::Italic
    } else {
        Style::Normal
    };
    Attrs::new()
        .family(family)
        .weight(weight)
        .style(font_style)
        .color(color)
        .metadata(pack_metadata(style, inline_asset_idx))
}

fn push_inline_asset(inline_assets: &mut Vec<Arc<RgbaImage>>, img: &Arc<RgbaImage>) -> usize {
    if let Some(pos) = inline_assets
        .iter()
        .position(|existing| Arc::ptr_eq(existing, img))
    {
        return pos + 1;
    }
    inline_assets.push(Arc::clone(img));
    inline_assets.len()
}

/// Convert Telegram UTF-16 entity offsets into UTF-8 byte ranges, sweep overlapping entities
/// into elementary non-overlapping intervals, and replace Twemoji/CustomEmoji with EM SPACE placeholders.
fn build_rich_spans(
    text: &str,
    entities: &[QuoteEntity],
    twemoji_map: &HashMap<String, Arc<RgbaImage>>,
    custom_emojis: &HashMap<String, Arc<RgbaImage>>,
    inline_assets: &mut Vec<Arc<RgbaImage>>,
) -> Vec<(String, usize, CtColor, usize)> {
    let utf16_to_byte = build_utf16_offset_map(text);
    let max_u16 = utf16_to_byte.len().saturating_sub(1);

    let mut resolved: Vec<(usize, usize, &QuoteEntityKind)> = Vec::new();
    let mut points = vec![0usize, text.len()];
    for ent in entities {
        let s_u16 = ent.offset_utf16.min(max_u16);
        let e_u16 = (ent.offset_utf16.saturating_add(ent.length_utf16)).min(max_u16);
        let s_byte = utf16_to_byte[s_u16];
        let e_byte = utf16_to_byte[e_u16];
        if s_byte < e_byte {
            resolved.push((s_byte, e_byte, &ent.kind));
            points.push(s_byte);
            points.push(e_byte);
        }
    }
    points.sort_unstable();
    points.dedup();

    let mut spans = Vec::new();
    for win in points.windows(2) {
        let (a, b) = (win[0], win[1]);
        if a >= b {
            continue;
        }
        let slice = &text[a..b];
        let mut style = 0usize;
        let mut custom_id: Option<&str> = None;

        for &(es, ee, kind) in &resolved {
            if es <= a && ee >= b {
                match kind {
                    QuoteEntityKind::Bold => style |= STYLE_BOLD,
                    QuoteEntityKind::Italic => style |= STYLE_ITALIC,
                    QuoteEntityKind::Underline => style |= STYLE_UNDERLINE,
                    QuoteEntityKind::Strikethrough => style |= STYLE_STRIKE,
                    QuoteEntityKind::Code => style |= STYLE_CODE,
                    QuoteEntityKind::Pre => style |= STYLE_PRE,
                    QuoteEntityKind::Link => style |= STYLE_LINK,
                    QuoteEntityKind::Spoiler => style |= STYLE_SPOILER,
                    QuoteEntityKind::Blockquote => style |= STYLE_QUOTE,
                    QuoteEntityKind::CustomEmoji(id) => custom_id = Some(id.as_str()),
                }
            }
        }

        let color = if style & STYLE_LINK != 0 {
            CtColor::rgba(116, 185, 255, 255)
        } else if style & (STYLE_CODE | STYLE_PRE) != 0 {
            CtColor::rgba(232, 200, 255, 255)
        } else {
            CtColor::rgba(244, 244, 250, 255)
        };

        if let Some(cid) = custom_id
            && let Some(img) = custom_emojis.get(cid)
        {
            let idx = push_inline_asset(inline_assets, img);
            spans.push(("\u{2003}".to_owned(), style, color, idx));
            continue;
        }

        spans.extend(build_plain_emoji_spans(
            slice,
            style,
            color,
            twemoji_map,
            inline_assets,
        ));
    }

    spans
}

fn build_plain_emoji_spans(
    text: &str,
    style: usize,
    color: CtColor,
    twemoji_map: &HashMap<String, Arc<RgbaImage>>,
    inline_assets: &mut Vec<Arc<RgbaImage>>,
) -> Vec<(String, usize, CtColor, usize)> {
    let mut out = Vec::new();
    let mut acc = String::new();
    for g in text.graphemes(true) {
        if is_emoji_grapheme(g)
            && let Some(img) = twemoji_map.get(g)
        {
            if !acc.is_empty() {
                out.push((std::mem::take(&mut acc), style, color, 0));
            }
            let idx = push_inline_asset(inline_assets, img);
            out.push(("\u{2003}".to_owned(), style, color, idx));
        } else {
            acc.push_str(g);
        }
    }
    if !acc.is_empty() {
        out.push((acc, style, color, 0));
    }
    out
}

pub fn build_utf16_offset_map(text: &str) -> Vec<usize> {
    let mut map = Vec::with_capacity(text.len() + 1);
    for (byte_idx, ch) in text.char_indices() {
        for _ in 0..ch.len_utf16() {
            map.push(byte_idx);
        }
    }
    map.push(text.len());
    map
}

fn measure_buffer_width(buf: &Buffer) -> f32 {
    buf.layout_runs().map(|r| r.line_w).fold(0.0f32, f32::max)
}

fn truncate_single_line(s: &str, max_chars: usize) -> String {
    let clean = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = clean.chars().collect();
    if chars.len() <= max_chars {
        clean
    } else {
        let mut out: String = chars[..max_chars.saturating_sub(1)].iter().collect();
        out.push('…');
        out
    }
}

#[allow(clippy::too_many_arguments)]
fn rounded_rect_path(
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
