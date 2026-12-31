mod chrome;
mod daily_badge;
mod special_cards;
mod stat_card;
mod text;

pub use daily_badge::paint_daily_badge;
pub use stat_card::paint_stat_card;
pub use text::build_utf16_offset_map;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use cosmic_text::{
    Attrs, Buffer, Color as CtColor, Family, FontSystem, Metrics, Shaping, SwashCache, Weight, Wrap,
};
use fast_image_resize::{FilterType as FirFilterType, ResizeAlg};
use image::RgbaImage;
use tiny_skia::{FillRule, Mask, Paint, Pixmap, PixmapPaint, Stroke, Transform};
use unicode_segmentation::UnicodeSegmentation;

use crate::error::{AppError, AppResult};
use crate::render::cards::{compose_album_collage, paint_backdrop, rounded_rect_path};
use crate::render::encode::{pixmap_to_straight_rgba, resize_rgba, straight_rgba_to_pixmap};
use crate::render::smart_crop::focal_crop_rect;
use crate::render::{
    LayoutRect, MIN_READABLE_BODY_PX_AT_208, QuoteBubbleInput, QuoteBubbleInspection,
    QuoteBubbleStyle, QuoteLayoutInspection, QuoteLayoutPreset, QuoteMediaKind, QuoteOutputFormat,
    QuoteRenderJob, QuoteSpecialCard,
};

use self::chrome::{draw_avatar, draw_bubble_chrome, fill_clipped_accent_bar};
use self::special_cards::{PreparedSpecial, draw_special_card, prepare_special_card};
use self::text::{
    STYLE_BOLD, attrs_from_style, build_plain_emoji_spans, build_rich_spans, draw_text_buffer,
    measure_buffer_width, truncate_single_line,
};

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

pub fn author_color_rgb(sender_id: i64) -> (u8, u8, u8) {
    let mixed = (sender_id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56;
    let idx = (mixed as usize) % AUTHOR_PALETTE.len();
    AUTHOR_PALETTE[idx]
}

/// Перекрашивает адаптивную (альфа-масочную) кастом-эмодзи в плоский RGB-тон.
/// Для полностью непрозрачных изображений (JPEG-превью) возвращает `None`:
/// их перекраска уничтожила бы картинку, вызывающий оставляет оригинал.
fn repaint_if_alpha_mask(img: &RgbaImage, rgb: Rgb) -> Option<RgbaImage> {
    if !img.pixels().any(|p| p.0[3] < 250) {
        return None;
    }
    let mut out = img.clone();
    for px in out.pixels_mut() {
        if px.0[3] > 0 {
            px.0[0] = rgb.0;
            px.0[1] = rgb.1;
            px.0[2] = rgb.2;
        }
    }
    Some(out)
}

// ── WCAG 2.1 contrast helpers ───────────────────────────────────────────────

fn srgb_to_linear(c: u8) -> f32 {
    let c = c as f32 / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn relative_luminance(rgb: Rgb) -> f32 {
    0.2126 * srgb_to_linear(rgb.0) + 0.7152 * srgb_to_linear(rgb.1) + 0.0722 * srgb_to_linear(rgb.2)
}

fn contrast_ratio(a: Rgb, b: Rgb) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

fn composite_over(fg: [u8; 4], bg: Rgb) -> Rgb {
    let a = fg[3] as f32 / 255.0;
    let inv = 1.0 - a;
    (
        (fg[0] as f32 * a + bg.0 as f32 * inv)
            .round()
            .clamp(0.0, 255.0) as u8,
        (fg[1] as f32 * a + bg.1 as f32 * inv)
            .round()
            .clamp(0.0, 255.0) as u8,
        (fg[2] as f32 * a + bg.2 as f32 * inv)
            .round()
            .clamp(0.0, 255.0) as u8,
    )
}

fn worst_contrast(text_colors: &[Rgb], bg_candidates: &[Rgb]) -> f32 {
    let mut min = f32::MAX;
    for tc in text_colors {
        for bg in bg_candidates {
            min = min.min(contrast_ratio(*tc, *bg));
        }
    }
    min
}

// ── Layout metrics ──────────────────────────────────────────────────────────

/// O(1) estimate of the album collage footprint (mirrors compose_album_collage
/// grid layout) so Phase 1 scoring doesn't composite/resize tiles 4×.
fn album_collage_dims(count: usize, max_w: f32, s: f32) -> (f32, f32) {
    let gap = 3.0 * s;
    let (cols, rows) = if count <= 2 {
        (count.max(1), 1)
    } else if count <= 4 {
        (2, 2)
    } else if count <= 6 {
        (3, 2)
    } else {
        (3, count.div_ceil(3))
    };
    let gap_w = gap * (cols.saturating_sub(1)) as f32;
    let cell = ((max_w - gap_w) / cols as f32).max(1.0);
    let w = (cell * cols as f32 + gap_w).min(max_w);
    let gap_h = gap * (rows.saturating_sub(1)) as f32;
    let h = cell * rows as f32 + gap_h;
    (w, h)
}

#[derive(Clone, Copy)]
struct LayoutMetrics {
    canvas_pad: f32,
    avatar_size: f32,
    avatar_gap: f32,
    bubble_pad_x: f32,
    bubble_pad_y: f32,
    max_bubble_w: f32,
    min_bubble_w: f32,
    group_gap_same: f32,
    group_gap_diff: f32,
    topic_font_size: f32,
    topic_line_h: f32,
    header_font_size: f32,
    header_line_h: f32,
    badge_font_size: f32,
    badge_line_h: f32,
    body_font_size: f32,
    body_line_h: f32,
    reply_font_size: f32,
    reply_line_h: f32,
    meta_font_size: f32,
    meta_line_h: f32,
    radius: f32,
    radius_grouped: f32,
    tail_size: f32,
    status_sz: f32,
    photo_max_h_crop_text: f32,
    photo_max_h_full_text: f32,
    photo_max_h_crop_only: f32,
    photo_max_h_full_only: f32,
    short_header_clamp: bool,
    wrap_header: bool,
    badge_pad_x: f32,
    badge_pad_y: f32,
    badge_gap_x: f32,
}

impl LayoutMetrics {
    fn for_preset(preset: QuoteLayoutPreset, max_bubble_w: f32) -> Self {
        match preset {
            QuoteLayoutPreset::Baseline => LayoutMetrics {
                canvas_pad: 6.0,
                avatar_size: 40.0,
                avatar_gap: 9.0,
                bubble_pad_x: 12.0,
                bubble_pad_y: 6.0,
                max_bubble_w,
                min_bubble_w: 128.0,
                group_gap_same: 3.0,
                group_gap_diff: 7.0,
                topic_font_size: 11.5,
                topic_line_h: 14.0,
                header_font_size: 14.5,
                header_line_h: 17.5,
                badge_font_size: 11.5,
                badge_line_h: 14.5,
                body_font_size: 15.0,
                body_line_h: 18.5,
                reply_font_size: 13.0,
                reply_line_h: 15.5,
                meta_font_size: 12.0,
                meta_line_h: 15.5,
                radius: 16.0,
                radius_grouped: 6.0,
                tail_size: 7.5,
                status_sz: 16.0,
                photo_max_h_crop_text: 150.0,
                photo_max_h_full_text: 240.0,
                photo_max_h_crop_only: 150.0,
                photo_max_h_full_only: 240.0,
                short_header_clamp: false,
                wrap_header: false,
                badge_pad_x: 6.0,
                badge_pad_y: 2.0,
                badge_gap_x: 10.0,
            },
            QuoteLayoutPreset::Compact => LayoutMetrics {
                canvas_pad: 4.0,
                avatar_size: 32.0,
                avatar_gap: 6.0,
                bubble_pad_x: 10.0,
                bubble_pad_y: 6.0,
                max_bubble_w,
                min_bubble_w: 88.0,
                group_gap_same: 2.5,
                group_gap_diff: 5.5,
                topic_font_size: 10.5,
                topic_line_h: 13.0,
                header_font_size: 13.2,
                header_line_h: 15.2,
                badge_font_size: 9.4,
                badge_line_h: 11.4,
                body_font_size: 18.5,
                body_line_h: 22.5,
                reply_font_size: 11.8,
                reply_line_h: 14.5,
                meta_font_size: 11.0,
                meta_line_h: 13.5,
                radius: 14.0,
                radius_grouped: 5.5,
                tail_size: 6.0,
                status_sz: 13.5,
                photo_max_h_crop_text: 135.0,
                photo_max_h_full_text: 175.0,
                photo_max_h_crop_only: 150.0,
                photo_max_h_full_only: 200.0,
                short_header_clamp: true,
                wrap_header: true,
                badge_pad_x: 4.5,
                badge_pad_y: 1.1,
                badge_gap_x: 6.0,
            },
            QuoteLayoutPreset::Wide => LayoutMetrics {
                canvas_pad: 2.5,
                avatar_size: 28.0,
                avatar_gap: 5.0,
                bubble_pad_x: 9.0,
                bubble_pad_y: 5.5,
                max_bubble_w,
                min_bubble_w: 84.0,
                group_gap_same: 2.5,
                group_gap_diff: 5.0,
                topic_font_size: 10.5,
                topic_line_h: 13.0,
                header_font_size: 13.0,
                header_line_h: 15.2,
                badge_font_size: 9.4,
                badge_line_h: 11.4,
                body_font_size: 18.5,
                body_line_h: 22.5,
                reply_font_size: 11.8,
                reply_line_h: 14.5,
                meta_font_size: 11.0,
                meta_line_h: 13.5,
                radius: 13.0,
                radius_grouped: 5.0,
                tail_size: 5.0,
                status_sz: 13.5,
                photo_max_h_crop_text: 135.0,
                photo_max_h_full_text: 175.0,
                photo_max_h_crop_only: 150.0,
                photo_max_h_full_only: 200.0,
                short_header_clamp: true,
                wrap_header: true,
                badge_pad_x: 4.5,
                badge_pad_y: 1.1,
                badge_gap_x: 6.0,
            },
        }
    }
}

fn followed_by_plain_body(msg: &QuoteBubbleInput, has_body: bool) -> bool {
    has_body
        && msg.reply.is_none()
        && msg.album_media.is_empty()
        && msg.media_rgba.is_none()
        && msg.special.is_none()
        && msg.quoted_fragment.is_none()
}

fn header_bottom_gap(wrapped: bool, direct_body: bool, s: f32) -> f32 {
    if !wrapped {
        2.5 * s
    } else if direct_body {
        9.0 * s
    } else {
        6.0 * s
    }
}

fn candidate_max_bubble_w(preset: QuoteLayoutPreset, show_avatar: bool) -> Vec<f32> {
    let base: &[f32] = match preset {
        QuoteLayoutPreset::Compact => &[210.0, 242.0, 270.0, 298.0],
        QuoteLayoutPreset::Wide => &[236.0, 268.0, 300.0, 332.0],
        QuoteLayoutPreset::Baseline => &[368.0],
    };
    let extra = if show_avatar {
        0.0
    } else {
        match preset {
            QuoteLayoutPreset::Compact => 28.0,
            QuoteLayoutPreset::Wide => 24.0,
            QuoteLayoutPreset::Baseline => 0.0,
        }
    };
    base.iter().map(|w| w + extra).collect()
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

/// Обрезает строку по графемам с «…», пока она не уложится в `avail_w`.
/// `shape` сам откатывает эмодзи-ассеты перед каждой пробой.
fn fit_ellipsis(text: &str, avail_w: f32, mut shape: impl FnMut(&str) -> Buffer) -> Buffer {
    let mut buf = shape(text);
    if measure_buffer_width(&buf) <= avail_w {
        return buf;
    }
    let graphemes: Vec<&str> = text.graphemes(true).collect();
    for keep in (0..graphemes.len()).rev() {
        buf = shape(&format!("{}…", graphemes[..keep].concat()));
        if keep <= 1 || measure_buffer_width(&buf) <= avail_w {
            break;
        }
    }
    buf
}

/// Где рисуется плашка роли относительно строк имени.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BadgePlacement {
    InlineFirstLine,
    InlineLastLine,
    SubRow,
}

/// Ширины визуальных строк буфера (минимум один элемент).
fn buffer_line_widths(buf: &Buffer) -> Vec<f32> {
    let widths: Vec<f32> = buf.layout_runs().map(|run| run.line_w).collect();
    if widths.is_empty() { vec![0.0] } else { widths }
}

struct PreparedBubble<'a> {
    input: &'a QuoteBubbleInput,
    is_service: bool,
    is_first_in_group: bool,
    is_last_in_group: bool,
    topic_buf: Option<Buffer>,
    topic_w: f32,
    header_buf: Option<Buffer>,
    badge_buf: Option<Buffer>,
    badge_w: f32,
    badge_bg_rgba: [u8; 4],
    header_line_widths: Vec<f32>,
    /// Полная высота шапки вместе с SubRow, без нижнего зазора.
    header_total_h: f32,
    header_truncated: bool,
    badge_placement: BadgePlacement,
    badge_pill_h: f32,
    status_sz: f32,
    status_gap: f32,
    reply_author_buf: Option<Buffer>,
    reply_text_buf: Option<Buffer>,
    reply_h: f32,
    album_pixmap: Option<Pixmap>,
    album_overflow_buf: Option<Buffer>,
    album_h: f32,
    media_img: Option<RgbaImage>,
    media_h: f32,
    special: Option<PreparedSpecial>,
    special_h: f32,
    partial_quote_buf: Option<Buffer>,
    partial_quote_h: f32,
    body_buf: Option<Buffer>,
    body_h: f32,
    body_w: f32,
    body_lines: usize,
    inline_assets: Vec<Arc<RgbaImage>>,
    bubble_w: f32,
    bubble_h: f32,
    /// Ширина нижней визуальной строки контента для safe-zone таймстампа.
    bottom_right_w: f32,
    /// Высота контента до резерва под таймстамп.
    raw_content_h: f32,
    y_offset: f32,
}

pub fn paint_quote(job: &QuoteRenderJob) -> AppResult<RgbaImage> {
    paint_quote_with_inspection(job).map(|(img, _)| img)
}

pub fn paint_quote_with_inspection(
    job: &QuoteRenderJob,
) -> AppResult<(RgbaImage, QuoteLayoutInspection)> {
    let mut lease = WorkerLease::acquire();
    let (font_system, swash_cache) = lease.parts_mut();

    let effective_preset = match job.output_format {
        QuoteOutputFormat::BackdropPhoto { .. } => QuoteLayoutPreset::Baseline,
        _ => job.layout_preset,
    };
    let two_phase = matches!(job.output_format, QuoteOutputFormat::WebpSticker { .. })
        && matches!(
            effective_preset,
            QuoteLayoutPreset::Compact | QuoteLayoutPreset::Wide
        );

    let (prepared, total_w, total_h, message_width, raster_scale, final_metrics) = if two_phase {
        // ── Phase 1: score candidate logical widths at s=1.0, no asset resize ──
        let candidates = candidate_max_bubble_w(effective_preset, job.show_avatar);
        let mut best: (f32, f32, f32, f32) = (candidates[0], 0.0, 0.0, f32::NEG_INFINITY);
        for &cand in &candidates {
            let m = LayoutMetrics::for_preset(effective_preset, cand);
            let (prep_c, tw, th, _mw) = prepare_bubbles(font_system, job, &m, 1.0, false)?;
            let lw = tw as f32;
            let lh = th as f32;
            // iOS minimum transparent height: pad short/wide layouts to 3:8.
            let eff_h = lh.max(lw * 3.0 / 8.0);
            let max_dim = lw.max(eff_h).max(1.0);
            let proj_px_208 = 208.0 * m.body_font_size / max_dim;
            let ar = lw / eff_h.max(1.0);
            let eff_px = if proj_px_208 <= 14.2 {
                proj_px_208
            } else {
                14.2 + (proj_px_208 - 14.2) * 0.22
            };
            let mut score = eff_px;
            if ar > 2.2 {
                score -= (ar - 2.2) * 0.6;
            }
            if ar < 0.75 {
                score -= (0.75 - ar) * 0.8;
            }
            if (1.15..=1.85).contains(&ar) {
                score += 0.45;
            }
            // Чуть более широкий кандидат лучше, чем имя с «…».
            if prep_c.iter().any(|b| b.header_truncated) {
                score -= 2.5;
            }
            if score > best.3 {
                best = (cand, lw, lh, score);
            }
        }
        let (best_cand, lw, lh, _score) = best;
        let logical_max = lw.max(lh).max(1.0);
        let fit_512 = 512.0 / logical_max;
        let exact_512_edge = matches!(
            job.output_format,
            QuoteOutputFormat::WebpSticker {
                exact_512_edge: true
            }
        );
        let raster_scale = if exact_512_edge {
            fit_512.clamp(0.25, 4.0)
        } else {
            fit_512.clamp(0.25, 2.35)
        };
        let m = LayoutMetrics::for_preset(effective_preset, best_cand);
        // ── Phase 2: real layout + asset resize at the winning scale ──
        let (prep, tw, th, mw) = prepare_bubbles(font_system, job, &m, raster_scale, true)?;
        (prep, tw, th, mw, raster_scale, m)
    } else {
        let raster_scale = job.scale.clamp(1.0, 4.0);
        let m = LayoutMetrics::for_preset(QuoteLayoutPreset::Baseline, 368.0);
        let (prep, tw, th, mw) = prepare_bubbles(font_system, job, &m, raster_scale, true)?;
        (prep, tw, th, mw, raster_scale, m)
    };

    const MAX_CANVAS_HEIGHT: u32 = 8192;
    const MAX_CANVAS_PIXELS: u64 = 16_000_000;
    if total_h > MAX_CANVAS_HEIGHT || u64::from(total_w) * u64::from(total_h) > MAX_CANVAS_PIXELS {
        return Err(AppError::Render(format!(
            "quote canvas too large ({total_w}x{total_h}); reduce message count or scale"
        )));
    }

    let mut pixmap = Pixmap::new(total_w.max(1), total_h.max(1))
        .ok_or_else(|| AppError::Render(format!("invalid pixmap size {total_w}x{total_h}")))?;

    let has_avatar_col = prepared.iter().any(|b| !b.is_service) && job.show_avatar;
    let mut inspections: Vec<QuoteBubbleInspection> = Vec::with_capacity(prepared.len());
    draw_prepared(
        &mut pixmap,
        font_system,
        swash_cache,
        job,
        &final_metrics,
        &prepared,
        total_w,
        message_width,
        raster_scale,
        has_avatar_col,
        &mut inspections,
    );

    drop(lease);

    let img = match job.output_format {
        QuoteOutputFormat::BackdropPhoto { backdrop } => {
            let s = raster_scale;
            let pad_x = (42.0 * s).round() as u32;
            let pad_y = (38.0 * s).round() as u32;
            let out_w = (pixmap.width() + pad_x * 2).max(520);
            let out_h = (pixmap.height() + pad_y * 2).max(320);
            let mut composed = Pixmap::new(out_w, out_h)
                .ok_or_else(|| AppError::Render("invalid backdrop pixmap".to_owned()))?;
            paint_backdrop(&mut composed, backdrop);
            let ox = ((out_w - pixmap.width()) / 2) as i32;
            let oy = ((out_h - pixmap.height()) / 2) as i32;
            composed.draw_pixmap(
                ox,
                oy,
                pixmap.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
            pixmap_to_straight_rgba(&composed)
        }
        _ => pixmap_to_straight_rgba(&pixmap),
    };

    let rendered_body_font_px = final_metrics.body_font_size * raster_scale;
    let canvas_max_dim = total_w.max(total_h) as f32;
    let total_body_lines = inspections.iter().map(|i| i.body_lines).sum();

    let inspection = QuoteLayoutInspection {
        preset: effective_preset,
        show_avatar: job.show_avatar,
        canvas_w: total_w,
        canvas_h: total_h,
        // Defaults; render_with_inspection in src/render/mod.rs fills these in.
        sticker_w: total_w,
        sticker_h: total_h,
        encoded_bytes_len: 0,
        is_lossless_webp: false,
        raster_scale,
        rendered_body_font_px,
        effective_body_px_160: rendered_body_font_px * (160.0 / canvas_max_dim),
        effective_body_px_208: rendered_body_font_px * (208.0 / canvas_max_dim),
        effective_body_px_240: rendered_body_font_px * (240.0 / canvas_max_dim),
        total_body_lines,
        fits_readability_budget: rendered_body_font_px * (208.0 / canvas_max_dim)
            >= MIN_READABLE_BODY_PX_AT_208,
        bubbles: inspections,
    };

    Ok((img, inspection))
}

#[allow(clippy::type_complexity)]
fn prepare_bubbles<'a>(
    font_system: &mut FontSystem,
    job: &'a QuoteRenderJob,
    metrics: &LayoutMetrics,
    s: f32,
    render_assets: bool,
) -> AppResult<(Vec<PreparedBubble<'a>>, u32, u32, f32)> {
    let canvas_pad = (metrics.canvas_pad * s).round();
    let avatar_size = (metrics.avatar_size * s).round();
    let avatar_gap = (metrics.avatar_gap * s).round();
    let bubble_pad_x = (metrics.bubble_pad_x * s).round();
    let bubble_pad_y = (metrics.bubble_pad_y * s).round();
    let max_bubble_w = (metrics.max_bubble_w * s).round();
    let min_bubble_w = (metrics.min_bubble_w * s).round();
    let max_content_w = max_bubble_w - 2.0 * bubble_pad_x;
    let group_gap_same = (metrics.group_gap_same * s).round();
    let group_gap_diff = (metrics.group_gap_diff * s).round();

    let topic_font_size = metrics.topic_font_size * s;
    let topic_line_h = metrics.topic_line_h * s;
    let header_font_size = metrics.header_font_size * s;
    let header_line_h = metrics.header_line_h * s;
    let badge_font_size = metrics.badge_font_size * s;
    let badge_line_h = metrics.badge_line_h * s;
    let body_font_size = metrics.body_font_size * s;
    let body_line_h = metrics.body_line_h * s;
    let reply_font_size = metrics.reply_font_size * s;
    let reply_line_h = metrics.reply_line_h * s;
    let meta_font_size = metrics.meta_font_size * s;
    let meta_line_h = metrics.meta_line_h * s;

    let has_non_service = job
        .messages
        .iter()
        .any(|m| !matches!(m.special, Some(QuoteSpecialCard::Service { .. })));
    let has_avatar_col = has_non_service && job.show_avatar;

    let mut prepared: Vec<PreparedBubble<'_>> = Vec::with_capacity(job.messages.len());
    let mut cur_y = canvas_pad;

    for (idx, msg) in job.messages.iter().enumerate() {
        let is_service = matches!(msg.special, Some(QuoteSpecialCard::Service { .. }));
        let prev_is_service = idx > 0
            && matches!(
                job.messages[idx - 1].special,
                Some(QuoteSpecialCard::Service { .. })
            );
        let next_is_service = idx + 1 < job.messages.len()
            && matches!(
                job.messages[idx + 1].special,
                Some(QuoteSpecialCard::Service { .. })
            );

        let is_first = is_service
            || idx == 0
            || prev_is_service
            || job.messages[idx - 1].sender_id != msg.sender_id;
        let is_last = is_service
            || idx + 1 == job.messages.len()
            || next_is_service
            || job.messages[idx + 1].sender_id != msg.sender_id;

        if idx > 0 {
            cur_y += if is_first {
                group_gap_diff
            } else {
                group_gap_same
            };
        }

        // Service pill fast-path
        if let Some(QuoteSpecialCard::Service { ref text }) = msg.special {
            let mut inline_assets = Vec::new();
            let mut tb = Buffer::new(font_system, Metrics::new(reply_font_size, reply_line_h));
            tb.set_wrap(Wrap::WordOrGlyph);
            tb.set_size(Some(max_bubble_w - 24.0 * s), None);
            let col = CtColor::rgba(232, 232, 246, 242);
            let spans = build_plain_emoji_spans(text, 0, col, &job.twemoji_map, &mut inline_assets);
            let refs: Vec<(&str, Attrs<'_>)> = spans
                .iter()
                .map(|(t, st, c, a)| (t.as_str(), attrs_from_style(*st, *c, *a)))
                .collect();
            let default_attrs = Attrs::new()
                .family(Family::Name("Noto Sans"))
                .weight(Weight::MEDIUM)
                .color(col);
            tb.set_rich_text(refs, &default_attrs, Shaping::Advanced, None);
            tb.shape_until_scroll(font_system, false);
            let tw = measure_buffer_width(&tb);
            let lines = tb.layout_runs().count().max(1);
            let pill_w = (tw + 24.0 * s).clamp(80.0 * s, max_bubble_w);
            let pill_h = (lines as f32 * reply_line_h + 12.0 * s).ceil();
            prepared.push(PreparedBubble {
                input: msg,
                is_service: true,
                is_first_in_group: true,
                is_last_in_group: true,
                topic_buf: None,
                topic_w: 0.0,
                header_buf: None,
                badge_buf: None,
                badge_w: 0.0,
                badge_bg_rgba: [0; 4],
                header_line_widths: Vec::new(),
                header_total_h: 0.0,
                header_truncated: false,
                badge_placement: BadgePlacement::InlineFirstLine,
                badge_pill_h: 0.0,
                status_sz: 0.0,
                status_gap: 0.0,
                reply_author_buf: None,
                reply_text_buf: None,
                reply_h: 0.0,
                album_pixmap: None,
                album_overflow_buf: None,
                album_h: 0.0,
                media_img: None,
                media_h: 0.0,
                special: Some(PreparedSpecial::Service {
                    text_buf: tb,
                    pill_w,
                    pill_h,
                }),
                special_h: pill_h,
                partial_quote_buf: None,
                partial_quote_h: 0.0,
                body_buf: None,
                body_h: 0.0,
                body_w: 0.0,
                body_lines: 0,
                inline_assets,
                bubble_w: pill_w,
                bubble_h: pill_h,
                bottom_right_w: 0.0,
                raw_content_h: 0.0,
                y_offset: cur_y,
            });
            cur_y += pill_h;
            continue;
        }

        let mut inline_assets: Vec<Arc<RgbaImage>> = Vec::new();
        let mut content_w = 0.0f32;
        let mut content_h = 0.0f32;
        let mut bottom_right_w = 0.0f32;

        // 0. Forum topic pill
        let (topic_buf, topic_w) = if is_first
            && job.show_topic_badge
            && let Some(tname) = msg.topic_name.as_deref().filter(|t| !t.trim().is_empty())
        {
            let label = format!("# {}", truncate_single_line(tname, 30));
            let col = CtColor::rgba(198, 186, 255, 245);
            let def = Attrs::new()
                .family(Family::Name("Noto Sans"))
                .weight(Weight::MEDIUM)
                .color(col);
            let avail_topic_w = (max_content_w - 14.0 * s).max(40.0 * s);
            let topic_assets_base = inline_assets.len();
            let tb = fit_ellipsis(&label, avail_topic_w, |text| {
                inline_assets.truncate(topic_assets_base);
                let spans = build_plain_emoji_spans(
                    text,
                    STYLE_BOLD,
                    col,
                    &job.twemoji_map,
                    &mut inline_assets,
                );
                let refs: Vec<(&str, Attrs<'_>)> = spans
                    .iter()
                    .map(|(t, st, c, a)| (t.as_str(), attrs_from_style(*st, *c, *a)))
                    .collect();
                let mut tb = Buffer::new(font_system, Metrics::new(topic_font_size, topic_line_h));
                tb.set_wrap(Wrap::None);
                tb.set_size(Some(avail_topic_w), Some(topic_line_h));
                tb.set_rich_text(refs, &def, Shaping::Advanced, None);
                tb.shape_until_scroll(font_system, false);
                tb
            });
            let tw = (measure_buffer_width(&tb) + 14.0 * s).min(max_content_w);
            content_w = content_w.max(tw);
            content_h += topic_line_h + 4.0 * s;
            (Some(tb), tw)
        } else {
            (None, 0.0)
        };

        if topic_buf.is_some() {
            bottom_right_w = topic_w;
        }

        // 1. Body: shaped BEFORE header so the short-header clamp knows body_w.
        //    (Asset indices stay valid: spans record their index at shape time and
        //    the final inline_assets vector accumulates in the same order.)
        let (body_buf, body_h, body_w, body_lines) = if !msg.text.is_empty() {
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
            let natural_w = measure_buffer_width(&bb);
            let lines = bb.layout_runs().count().max(1);
            let bh = lines as f32 * body_line_h;
            content_w = content_w.max(natural_w);
            content_h += bh;
            (Some(bb), bh, natural_w, lines)
        } else {
            (None, 0.0, 0.0, 0)
        };

        // 2. Шапка автора: имя, плашка роли и премиум-статус
        let mut status_sz = 0.0f32;
        let mut status_gap = 0.0f32;
        let mut header_buf: Option<Buffer> = None;
        let mut badge_buf: Option<Buffer> = None;
        let mut badge_bg_rgba = [0u8; 4];
        let mut badge_w = 0.0f32;
        let mut header_line_widths: Vec<f32> = Vec::new();
        let mut header_total_h = 0.0f32;
        let mut header_truncated = false;
        let mut badge_placement = BadgePlacement::InlineFirstLine;
        let badge_pad_x = metrics.badge_pad_x * s;
        let badge_pill_h = badge_line_h + 2.0 * metrics.badge_pad_y * s;

        if is_first {
            let has_status = msg.emoji_status.is_some();
            if has_status {
                status_sz = (metrics.status_sz * s).round().max(10.0);
                status_gap = (4.0 * s).round();
            }
            let status_extra = status_gap + status_sz;

            // Короткой цитате разрешен небольшой вылет шапки за ширину текста.
            let is_short_quote = !msg.text.is_empty()
                && (msg.text.graphemes(true).count() <= 16
                    || msg.text.split_whitespace().count() <= 2)
                && msg.media_rgba.is_none()
                && msg.album_media.is_empty()
                && msg.reply.is_none()
                && msg.quoted_fragment.is_none()
                && msg.special.is_none();
            let avail_hdr_w = if metrics.wrap_header && metrics.short_header_clamp && is_short_quote
            {
                (body_w + 56.0 * s).max(242.0 * s).min(max_content_w)
            } else {
                max_content_w
            };

            if job.show_role_badge
                && let Some(badge) = msg
                    .role_badge
                    .as_ref()
                    .filter(|b| !b.text.trim().is_empty())
            {
                let attrs = Attrs::new()
                    .family(Family::Name("Noto Sans"))
                    .weight(Weight::MEDIUM)
                    .color(CtColor::rgba(
                        badge.text_rgba[0],
                        badge.text_rgba[1],
                        badge.text_rgba[2],
                        badge.text_rgba[3],
                    ));
                let mut shape_badge = |text: &str, width: f32| {
                    let mut b =
                        Buffer::new(font_system, Metrics::new(badge_font_size, badge_line_h));
                    b.set_wrap(Wrap::None);
                    b.set_size(Some(width), Some(badge_line_h));
                    b.set_text(text, &attrs, Shaping::Advanced, None);
                    b.shape_until_scroll(font_system, false);
                    b
                };
                let b = if metrics.wrap_header {
                    let avail = (avail_hdr_w - 2.0 * badge_pad_x).max(32.0 * s);
                    fit_ellipsis(badge.text.trim(), avail, |t| shape_badge(t, avail))
                } else {
                    shape_badge(badge.text.trim(), max_content_w * 0.45)
                };
                badge_w = measure_buffer_width(&b) + 2.0 * badge_pad_x;
                badge_bg_rgba = badge.bg_rgba;
                badge_buf = Some(b);
            }

            let has_badge = badge_w > 0.0;
            let badge_extra = if has_badge {
                metrics.badge_gap_x * s + badge_w
            } else {
                0.0
            };

            let (ar, ag, ab) = author_color_rgb(msg.sender_id);
            let header_color = CtColor::rgba(ar, ag, ab, 255);
            let default_attrs = Attrs::new()
                .family(Family::Name("Noto Sans"))
                .weight(Weight::SEMIBOLD)
                .color(header_color);
            let assets_base = inline_assets.len();
            let mut shape_name = |assets: &mut Vec<Arc<RgbaImage>>,
                                  text: &str,
                                  wrap: Wrap,
                                  width: f32,
                                  height: Option<f32>|
             -> Buffer {
                let spans = build_plain_emoji_spans(
                    text,
                    STYLE_BOLD,
                    header_color,
                    &job.twemoji_map,
                    assets,
                );
                let refs: Vec<(&str, Attrs<'_>)> = spans
                    .iter()
                    .map(|(t, st, c, a)| (t.as_str(), attrs_from_style(*st, *c, *a)))
                    .collect();
                let mut b = Buffer::new(font_system, Metrics::new(header_font_size, header_line_h));
                b.set_wrap(wrap);
                b.set_size(Some(width), height);
                b.set_rich_text(
                    refs,
                    &default_attrs,
                    Shaping::Advanced,
                    Some(cosmic_text::Align::Left),
                );
                b.shape_until_scroll(font_system, false);
                b
            };
            let one_line_h = Some(header_line_h * 1.2);

            if !metrics.wrap_header {
                let max_name_w = (max_content_w - badge_extra - status_extra).max(40.0 * s);
                let mut hb = shape_name(
                    &mut inline_assets,
                    &msg.sender_name,
                    Wrap::None,
                    max_name_w,
                    one_line_h,
                );
                let mut nw = measure_buffer_width(&hb);
                header_truncated = nw > max_name_w;
                if header_truncated {
                    let graphemes: Vec<&str> = msg.sender_name.graphemes(true).collect();
                    for keep in (0..graphemes.len()).rev() {
                        inline_assets.truncate(assets_base);
                        let cand = format!("{}…", graphemes[..keep].concat());
                        let tb = shape_name(
                            &mut inline_assets,
                            &cand,
                            Wrap::None,
                            max_name_w,
                            one_line_h,
                        );
                        let cw = measure_buffer_width(&tb);
                        if cw <= max_name_w || keep <= 1 {
                            hb = tb;
                            nw = cw;
                            break;
                        }
                    }
                }
                header_line_widths = vec![nw];
                header_total_h = header_line_h;
                content_w = content_w.max(nw + status_extra + badge_extra);
                content_h += header_line_h + 1.5 * s;
                header_buf = Some(hb);
            } else {
                // Сначала меряем естественную ширину имени в одну строку.
                let probe = shape_name(
                    &mut inline_assets,
                    &msg.sender_name,
                    Wrap::None,
                    avail_hdr_w * 4.0,
                    one_line_h,
                );
                let probe_widths = buffer_line_widths(&probe);
                let single_w = measure_buffer_width(&probe);
                inline_assets.truncate(assets_base);

                let row_w;
                if probe_widths.len() == 1 && single_w + status_extra + badge_extra <= avail_hdr_w {
                    header_buf = Some(shape_name(
                        &mut inline_assets,
                        &msg.sender_name,
                        Wrap::None,
                        avail_hdr_w,
                        one_line_h,
                    ));
                    header_line_widths = vec![single_w];
                    header_total_h = header_line_h;
                    row_w = single_w + status_extra + badge_extra;
                } else {
                    // Перенос имени; статус должен помещаться после последней строки.
                    let mut shape_wrapped = |assets: &mut Vec<Arc<RgbaImage>>,
                                             text: &str|
                     -> (Buffer, Vec<f32>) {
                        assets.truncate(assets_base);
                        let mut buf =
                            shape_name(assets, text, Wrap::WordOrGlyph, avail_hdr_w, None);
                        let mut widths = buffer_line_widths(&buf);
                        let last = widths.last().copied().unwrap_or(0.0);
                        if widths.len() <= 2 && last + status_extra > avail_hdr_w {
                            assets.truncate(assets_base);
                            let w = (avail_hdr_w - status_extra).max(40.0 * s);
                            let nbuf = shape_name(assets, text, Wrap::WordOrGlyph, w, None);
                            let nwidths = buffer_line_widths(&nbuf);
                            if widths.len() == 1 || nwidths.len() <= 2 {
                                (buf, widths) = (nbuf, nwidths);
                            } else {
                                assets.truncate(assets_base);
                                buf =
                                    shape_name(assets, text, Wrap::WordOrGlyph, avail_hdr_w, None);
                            }
                        }
                        (buf, widths)
                    };
                    let fits = |w: &[f32]| {
                        w.len() <= 2
                            && w.last().copied().unwrap_or(0.0) + status_extra <= avail_hdr_w
                    };
                    let (mut hb, mut widths) = shape_wrapped(&mut inline_assets, &msg.sender_name);
                    if !fits(&widths) {
                        header_truncated = true;
                        let graphemes: Vec<&str> = msg.sender_name.graphemes(true).collect();
                        for keep in (0..graphemes.len()).rev() {
                            let cand = format!("{}…", graphemes[..keep].concat().trim_end());
                            (hb, widths) = shape_wrapped(&mut inline_assets, &cand);
                            if keep <= 1 || fits(&widths) {
                                break;
                            }
                        }
                    }

                    let n_lines = widths.len().max(1);
                    let last_w = widths.last().copied().unwrap_or(0.0);
                    let max_line_w = widths.iter().copied().fold(0.0f32, f32::max);
                    let tail_w = last_w + status_extra;
                    let names_h = n_lines as f32 * header_line_h;

                    if has_badge && n_lines >= 2 && tail_w + badge_extra <= avail_hdr_w {
                        badge_placement = BadgePlacement::InlineLastLine;
                        header_total_h = names_h;
                        row_w = max_line_w.max(tail_w + badge_extra).min(avail_hdr_w);
                    } else if has_badge {
                        badge_placement = BadgePlacement::SubRow;
                        header_total_h = names_h + 1.5 * s + badge_pill_h;
                        let first_extra = if n_lines == 1 { status_extra } else { 0.0 };
                        row_w = (max_line_w + first_extra)
                            .max(tail_w)
                            .max(badge_w)
                            .min(avail_hdr_w);
                    } else {
                        badge_placement = BadgePlacement::InlineLastLine;
                        header_total_h = names_h;
                        row_w = max_line_w.max(tail_w).min(avail_hdr_w);
                    }
                    header_line_widths = widths;
                    header_buf = Some(hb);
                }
                content_w = content_w.max(row_w);
                let wrapped =
                    header_line_widths.len() > 1 || badge_placement == BadgePlacement::SubRow;
                let direct_body = followed_by_plain_body(msg, body_buf.is_some());
                content_h += header_total_h + header_bottom_gap(wrapped, direct_body, s);
            }
        }

        if header_buf.is_some() {
            let status_extra = status_gap + status_sz;
            let row_right_w = header_line_widths.last().copied().unwrap_or(0.0) + status_extra;
            bottom_right_w = if badge_buf.is_some() && badge_placement != BadgePlacement::SubRow {
                row_right_w.max(content_w)
            } else if badge_buf.is_some() {
                badge_w
            } else {
                row_right_w
            };
        }

        // 3. Reply preview bar
        let (reply_author_buf, reply_text_buf, reply_h) = if let Some(ref rep) = msg.reply {
            let (rr, rg, rb) = author_color_rgb(rep.author_id);
            let avail_w = (max_content_w - 20.0 * s).max(48.0 * s);

            let ra_attrs = Attrs::new()
                .family(Family::Name("Noto Sans"))
                .weight(Weight::SEMIBOLD)
                .color(CtColor::rgba(rr, rg, rb, 255));
            let ra = fit_ellipsis(&rep.author_name, avail_w, |text| {
                let mut ra = Buffer::new(font_system, Metrics::new(reply_font_size, reply_line_h));
                ra.set_wrap(Wrap::None);
                ra.set_size(Some(avail_w), Some(reply_line_h));
                ra.set_text(text, &ra_attrs, Shaping::Advanced, None);
                ra.shape_until_scroll(font_system, false);
                ra
            });

            let snippet = truncate_single_line(&rep.snippet, 48);
            let rt_color = CtColor::rgba(202, 198, 220, 238);
            let rt_attrs = Attrs::new()
                .family(Family::Name("Noto Sans"))
                .color(rt_color);
            let rt_assets_base = inline_assets.len();
            let rt = fit_ellipsis(&snippet, avail_w, |text| {
                inline_assets.truncate(rt_assets_base);
                let spans = build_plain_emoji_spans(
                    text,
                    0,
                    rt_color,
                    &job.twemoji_map,
                    &mut inline_assets,
                );
                let refs: Vec<(&str, Attrs<'_>)> = spans
                    .iter()
                    .map(|(t, st, c, a)| (t.as_str(), attrs_from_style(*st, *c, *a)))
                    .collect();
                let mut rt = Buffer::new(font_system, Metrics::new(reply_font_size, reply_line_h));
                rt.set_wrap(Wrap::None);
                rt.set_size(Some(avail_w), Some(reply_line_h * 1.2));
                rt.set_rich_text(refs, &rt_attrs, Shaping::Advanced, None);
                rt.shape_until_scroll(font_system, false);
                rt
            });

            let rw = (measure_buffer_width(&ra).max(measure_buffer_width(&rt)) + 20.0 * s)
                .min(max_content_w);
            let rh = reply_line_h * 2.0 + 7.0 * s;
            content_w = content_w.max(rw);
            content_h += rh + 4.0 * s;
            bottom_right_w = rw;
            (Some(ra), Some(rt), rh)
        } else {
            (None, None, 0.0)
        };

        // 4a. Album collage
        let is_video_note = matches!(msg.special, Some(QuoteSpecialCard::VideoNote { .. }));
        let (album_pixmap, album_overflow_buf, album_h) = if msg.album_media.len() >= 2 {
            let text_gap = if !msg.text.is_empty() || msg.quoted_fragment.is_some() {
                5.0 * s
            } else {
                1.0 * s
            };
            if render_assets {
                let (pm, overflow) = compose_album_collage(&msg.album_media, max_content_w, s)?;
                let ah = pm.height() as f32;
                let aw = pm.width() as f32;
                let ov_buf = if overflow > 0 {
                    let mut ob = Buffer::new(font_system, Metrics::new(20.0 * s, 26.0 * s));
                    ob.set_wrap(Wrap::None);
                    ob.set_size(Some(80.0 * s), Some(28.0 * s));
                    let attrs = Attrs::new()
                        .family(Family::Name("Noto Sans"))
                        .weight(Weight::BOLD)
                        .color(CtColor::rgba(255, 255, 255, 252));
                    ob.set_text(&format!("+{overflow}"), &attrs, Shaping::Advanced, None);
                    ob.shape_until_scroll(font_system, false);
                    Some(ob)
                } else {
                    None
                };
                content_w = content_w.max(aw);
                content_h += ah + text_gap;
                bottom_right_w = aw;
                (Some(pm), ov_buf, ah)
            } else {
                let (aw, ah) = album_collage_dims(msg.album_media.len(), max_content_w, s);
                content_w = content_w.max(aw);
                content_h += ah + text_gap;
                bottom_right_w = aw;
                (None, None, ah)
            }
        } else {
            (None, None, 0.0)
        };

        // 4b. Single embedded media
        let (media_img, media_h) = if msg.album_media.len() < 2
            && !is_video_note
            && let Some(ref raw_media) = msg.media_rgba
        {
            let is_sticker = msg.media_kind == QuoteMediaKind::Sticker;
            let crop_rect = if job.smart_crop && !is_sticker {
                Some(focal_crop_rect(raw_media, 2.2))
            } else {
                None
            };
            let (src_w, src_h) = match crop_rect {
                Some((_, _, cw, ch)) => (cw, ch),
                None => (raw_media.width(), raw_media.height()),
            };
            let has_text_for_media = !msg.text.is_empty() || msg.quoted_fragment.is_some();
            let (mw, mh) = if is_sticker {
                let max_sticker_edge = (192.0 * s).min(max_content_w);
                let min_upscale_edge = (128.0 * s).min(max_sticker_edge);
                let longest = src_w.max(src_h).max(1) as f32;
                let scale_f = if longest < min_upscale_edge {
                    min_upscale_edge / longest
                } else {
                    (max_sticker_edge / longest).min(1.0)
                };
                (
                    ((src_w as f32 * scale_f).round() as u32).max(1),
                    ((src_h as f32 * scale_f).round() as u32).max(1),
                )
            } else {
                let max_mh = (if job.smart_crop {
                    if has_text_for_media {
                        metrics.photo_max_h_crop_text
                    } else {
                        metrics.photo_max_h_crop_only
                    }
                } else if has_text_for_media {
                    metrics.photo_max_h_full_text
                } else {
                    metrics.photo_max_h_full_only
                }) * s;
                let scale_f = (max_content_w / src_w.max(1) as f32)
                    .min(max_mh / src_h.max(1) as f32)
                    .min(1.0);
                (
                    ((src_w as f32 * scale_f).round() as u32).max(1),
                    ((src_h as f32 * scale_f).round() as u32).max(1),
                )
            };
            let resized = if render_assets {
                Some(resize_rgba(
                    raw_media,
                    crop_rect,
                    mw,
                    mh,
                    ResizeAlg::Convolution(FirFilterType::CatmullRom),
                )?)
            } else {
                None
            };
            content_w = content_w.max(mw as f32);
            content_h += mh as f32
                + if !msg.text.is_empty() || msg.quoted_fragment.is_some() {
                    5.0 * s
                } else {
                    1.0 * s
                };
            bottom_right_w = mw as f32;
            (resized, mh as f32)
        } else {
            (None, 0.0)
        };

        // 4c. Special rich card
        let (special, special_h) = if let Some(ref spec) = msg.special {
            let prepared_spec = prepare_special_card(
                font_system,
                spec,
                max_content_w,
                s,
                meta_font_size,
                meta_line_h,
                reply_font_size,
                reply_line_h,
                body_font_size,
                body_line_h,
                &job.twemoji_map,
                &mut inline_assets,
            );
            let (sw, sh) = match &prepared_spec {
                PreparedSpecial::Poll { card_w, card_h, .. }
                | PreparedSpecial::Voice { card_w, card_h, .. }
                | PreparedSpecial::Audio { card_w, card_h, .. }
                | PreparedSpecial::Contact { card_w, card_h, .. }
                | PreparedSpecial::Document { card_w, card_h, .. }
                | PreparedSpecial::Banner { card_w, card_h, .. } => (*card_w, *card_h),
                PreparedSpecial::VideoNote { diameter, .. } => (*diameter, *diameter),
                PreparedSpecial::Location { map_w, card_h, .. } => (*map_w, *card_h),
                PreparedSpecial::Service { pill_w, pill_h, .. } => (*pill_w, *pill_h),
            };
            content_w = content_w.max(sw);
            content_h += sh
                + if !msg.text.is_empty() || msg.quoted_fragment.is_some() {
                    5.0 * s
                } else {
                    1.0 * s
                };
            // draw_special_card заполняет inner_w, поэтому для safe-zone
            // таймстампа берем всю внутреннюю ширину.
            bottom_right_w = max_content_w;
            (Some(prepared_spec), sh)
        } else {
            (None, 0.0)
        };

        // 4d. Framed partial quote
        let (partial_quote_buf, partial_quote_h) = if let Some(ref frag) = msg.quoted_fragment
            && !frag.text.trim().is_empty()
        {
            let inner_w = (max_content_w - 28.0 * s).max(80.0 * s);
            let spans = build_rich_spans(
                &frag.text,
                &frag.entities,
                &job.twemoji_map,
                &msg.custom_emojis,
                &mut inline_assets,
            );
            let mut qb = Buffer::new(font_system, Metrics::new(body_font_size, body_line_h));
            qb.set_wrap(Wrap::WordOrGlyph);
            qb.set_size(Some(inner_w), None);
            let default_attrs = Attrs::new()
                .family(Family::Name("Noto Sans"))
                .color(CtColor::rgba(246, 246, 254, 255));
            let rich_refs: Vec<(&str, Attrs<'_>)> = spans
                .iter()
                .map(|(txt, style, color, asset_idx)| {
                    (txt.as_str(), attrs_from_style(*style, *color, *asset_idx))
                })
                .collect();
            qb.set_rich_text(rich_refs, &default_attrs, Shaping::Advanced, None);
            qb.shape_until_scroll(font_system, false);

            let qw = measure_buffer_width(&qb) + 28.0 * s;
            let lines = qb.layout_runs().count().max(1);
            let qh = lines as f32 * body_line_h + 9.0 * s;
            content_w = content_w.max(qw.min(max_content_w));
            content_h += qh + if !msg.text.is_empty() { 4.0 * s } else { 0.0 };
            // Для safe-zone таймстампа ширина фрагмента ограничена
            // внутренней шириной пузыря.
            bottom_right_w = qw.min(max_content_w);
            (Some(qb), qh)
        } else {
            (None, 0.0)
        };

        // Тело цитаты всегда идет ниже остальных блоков.
        if let Some(ref bb) = body_buf {
            bottom_right_w = bb.layout_runs().last().map(|r| r.line_w).unwrap_or(0.0);
        }

        let bubble_w = (content_w + 2.0 * bubble_pad_x).clamp(min_bubble_w, max_bubble_w);
        let bubble_h = if has_avatar_col {
            (content_h + 2.0 * bubble_pad_y).max(avatar_size)
        } else {
            content_h + 2.0 * bubble_pad_y
        };

        prepared.push(PreparedBubble {
            input: msg,
            is_service: false,
            is_first_in_group: is_first,
            is_last_in_group: is_last,
            topic_buf,
            topic_w,
            header_buf,
            badge_buf,
            badge_w,
            badge_bg_rgba,
            header_line_widths,
            header_total_h,
            header_truncated,
            badge_placement,
            badge_pill_h,
            status_sz,
            status_gap,
            reply_author_buf,
            reply_text_buf,
            reply_h,
            album_pixmap,
            album_overflow_buf,
            album_h,
            media_img,
            media_h,
            special,
            special_h,
            partial_quote_buf,
            partial_quote_h,
            body_buf,
            body_h,
            body_w,
            body_lines,
            inline_assets,
            bubble_w,
            bubble_h,
            bottom_right_w,
            raw_content_h: content_h,
            y_offset: cur_y,
        });

        cur_y += bubble_h;
    }

    let max_bw = prepared
        .iter()
        .map(|b| b.bubble_w)
        .fold(min_bubble_w, f32::max);
    let message_width = prepared
        .iter()
        .filter(|bubble| !bubble.is_service)
        .map(|bubble| bubble.bubble_w)
        .fold(min_bubble_w, f32::max);
    let total_w = if has_avatar_col {
        (canvas_pad * 2.0 + avatar_size + avatar_gap + max_bw).ceil() as u32
    } else {
        (canvas_pad * 2.0 + max_bw).ceil() as u32
    };
    let prelim_total_h = (cur_y + canvas_pad).ceil() as u32;
    // Резерв под таймстамп Telegram в правом нижнем углу стикера.
    if matches!(job.output_format, QuoteOutputFormat::WebpSticker { .. })
        && let Some(last) = prepared.last_mut()
    {
        // Размер таймстампа пропорционален большей стороне холста, а не s:
        // на вытянутых цитатах s уже уменьшен относительно logical_max.
        let eff_h = (prelim_total_h as f32).max(total_w as f32 * 3.0 / 8.0);
        let ref_dim = (total_w as f32).max(eff_h);
        let ts_outer_w = ref_dim * 0.23;
        let ts_clear_h = ref_dim * 0.075;
        // encode_webp_sticker выставляет y_off = (min_h - fh) / 3, поэтому
        // 2/3 дефицита до соотношения 3:8 остается под холстом. Рост пузыря
        // на k урезает дефицит на k, запас снизу равен 2/3 * D + k/3,
        // отсюда нужное k = 3T - 2D с ограничением сверху на T.
        let deficit = (total_w as f32 * 3.0 / 8.0 - prelim_total_h as f32).max(0.0);
        let needed_h = (3.0 * ts_clear_h - 2.0 * deficit)
            .clamp(0.0, ts_clear_h)
            .ceil();
        if needed_h > 0.0 {
            if !last.is_service {
                let bubble_x = if has_avatar_col {
                    canvas_pad + avatar_size + avatar_gap
                } else {
                    canvas_pad
                };
                let right_edge = bubble_x + bubble_pad_x + last.bottom_right_w;
                if right_edge > total_w as f32 - ts_outer_w {
                    let old_bh = last.bubble_h;
                    let new_bh = if has_avatar_col {
                        (last.raw_content_h + needed_h + 2.0 * bubble_pad_y).max(avatar_size)
                    } else {
                        last.raw_content_h + needed_h + 2.0 * bubble_pad_y
                    };
                    last.bubble_h = new_bh;
                    cur_y += new_bh - old_bh;
                }
            } else {
                let px = (total_w as f32 - last.bubble_w) * 0.5;
                if px + last.bubble_w > total_w as f32 - ts_outer_w {
                    cur_y += needed_h;
                }
            }
        }
    }
    let total_h = (cur_y + canvas_pad).ceil() as u32;

    Ok((prepared, total_w, total_h, message_width))
}

#[allow(clippy::too_many_arguments)]
fn draw_prepared(
    pixmap: &mut Pixmap,
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    job: &QuoteRenderJob,
    metrics: &LayoutMetrics,
    prepared: &[PreparedBubble<'_>],
    total_w: u32,
    message_width: f32,
    s: f32,
    has_avatar_col: bool,
    inspections: &mut Vec<QuoteBubbleInspection>,
) {
    let canvas_pad = (metrics.canvas_pad * s).round();
    let avatar_size = (metrics.avatar_size * s).round();
    let avatar_gap = (metrics.avatar_gap * s).round();
    let bubble_pad_x = (metrics.bubble_pad_x * s).round();
    let topic_line_h = metrics.topic_line_h * s;
    let header_line_h = metrics.header_line_h * s;
    let reply_line_h = metrics.reply_line_h * s;
    let r = metrics.radius * s;
    let r_grouped = metrics.radius_grouped * s;
    let tail_size = metrics.tail_size * s;

    let light_wp: Rgb = (0xF4, 0xF4, 0xF7);
    let dark_wp: Rgb = (0x0F, 0x12, 0x1A);

    let bubble_x = if has_avatar_col {
        canvas_pad + avatar_size + avatar_gap
    } else {
        canvas_pad
    };
    let mut emoji_pixmap_cache: HashMap<(usize, u32), Option<Pixmap>> = HashMap::new();

    for pb in prepared {
        if pb.is_service {
            if let Some(PreparedSpecial::Service {
                ref text_buf,
                pill_w,
                pill_h,
            }) = pb.special
            {
                let px = ((total_w as f32) - pill_w) * 0.5;
                let py = pb.y_offset;
                let rad = pill_h * 0.5;
                if let Some(path) = rounded_rect_path(px, py, pill_w, pill_h, rad, rad, rad, rad) {
                    let mut fill = Paint::default();
                    fill.set_color_rgba8(24, 22, 42, 198);
                    fill.anti_alias = true;
                    pixmap.fill_path(&path, &fill, FillRule::Winding, Transform::identity(), None);
                    let mut border = Paint::default();
                    border.set_color_rgba8(255, 255, 255, 42);
                    border.anti_alias = true;
                    pixmap.stroke_path(
                        &path,
                        &border,
                        &Stroke {
                            width: (1.0 * s).max(1.0),
                            ..Stroke::default()
                        },
                        Transform::identity(),
                        None,
                    );
                }
                draw_text_buffer(
                    pixmap,
                    font_system,
                    swash_cache,
                    text_buf,
                    px + 12.0 * s,
                    py + 6.0 * s,
                    s,
                    &pb.inline_assets,
                    &mut emoji_pixmap_cache,
                );

                let pill_bg_l = composite_over([24, 22, 42, 198], light_wp);
                let pill_bg_d = composite_over([24, 22, 42, 198], dark_wp);
                inspections.push(QuoteBubbleInspection {
                    is_service: true,
                    bubble_rect: LayoutRect {
                        x: px,
                        y: py,
                        w: pill_w,
                        h: pill_h,
                    },
                    avatar_rect: None,
                    header_rect: None,
                    header_line_rects: Vec::new(),
                    badge_rect: None,
                    topic_rect: None,
                    reply_rect: None,
                    media_rect: None,
                    partial_quote_rect: None,
                    body_rect: None,
                    body_lines: 0,
                    min_contrast_on_light: contrast_ratio((232, 232, 246), pill_bg_l),
                    min_contrast_on_dark: contrast_ratio((232, 232, 246), pill_bg_d),
                });
            }
            continue;
        }

        let bx = bubble_x;
        let by = pb.y_offset;
        let bw = message_width;
        let bh = pb.bubble_h;
        let accent = author_color_rgb(pb.input.sender_id);

        let (r_tl, r_tr, r_br, r_bl, ts) = match job.style {
            QuoteBubbleStyle::Glass => (
                if pb.is_first_in_group { r } else { r_grouped },
                r,
                r,
                if pb.is_last_in_group { r } else { r_grouped },
                if has_avatar_col && pb.is_last_in_group {
                    tail_size
                } else {
                    0.0
                },
            ),
            QuoteBubbleStyle::Classic => (r, r, r, r, 0.0),
        };
        draw_bubble_chrome(
            pixmap, bx, by, bw, bh, r_tl, r_tr, r_br, r_bl, ts, s, job.style,
        );

        let avatar_rect = if has_avatar_col && pb.is_last_in_group {
            let ax = canvas_pad;
            let ay = by + bh - avatar_size;
            draw_avatar(
                pixmap,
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
            Some(LayoutRect {
                x: ax,
                y: ay,
                w: avatar_size,
                h: avatar_size,
            })
        } else {
            None
        };

        let cx = bx + bubble_pad_x;
        let mut cy = by + (metrics.bubble_pad_y * s).round();

        let mut topic_rect = None;
        if let Some(ref tb) = pb.topic_buf {
            let ph = topic_line_h + 3.0 * s;
            let pw = pb.topic_w;
            let rad = ph * 0.5;
            if let Some(pill) = rounded_rect_path(cx, cy, pw, ph, rad, rad, rad, rad) {
                let mut fill = Paint::default();
                fill.set_color_rgba8(148, 130, 255, 38);
                fill.anti_alias = true;
                pixmap.fill_path(&pill, &fill, FillRule::Winding, Transform::identity(), None);
                let mut rim = Paint::default();
                rim.set_color_rgba8(184, 168, 255, 76);
                rim.anti_alias = true;
                pixmap.stroke_path(
                    &pill,
                    &rim,
                    &Stroke {
                        width: (0.9 * s).max(1.0),
                        ..Stroke::default()
                    },
                    Transform::identity(),
                    None,
                );
            }
            draw_text_buffer(
                pixmap,
                font_system,
                swash_cache,
                tb,
                cx + 7.0 * s,
                cy + 1.5 * s,
                s,
                &pb.inline_assets,
                &mut emoji_pixmap_cache,
            );
            topic_rect = Some(LayoutRect {
                x: cx,
                y: cy,
                w: pw,
                h: ph,
            });
            cy += topic_line_h + 4.0 * s;
        }

        let mut header_rect = None;
        let mut header_line_rects: Vec<LayoutRect> = Vec::new();
        let mut badge_rect = None;
        if let Some(ref hb) = pb.header_buf {
            draw_text_buffer(
                pixmap,
                font_system,
                swash_cache,
                hb,
                cx,
                cy,
                s,
                &pb.inline_assets,
                &mut emoji_pixmap_cache,
            );

            let status_extra = pb.status_gap + pb.status_sz;
            let n_lines = pb.header_line_widths.len().max(1);
            let last_top = cy + (n_lines - 1) as f32 * header_line_h;
            for (li, &lw) in pb.header_line_widths.iter().enumerate() {
                let extra = if li + 1 == n_lines { status_extra } else { 0.0 };
                header_line_rects.push(LayoutRect {
                    x: cx,
                    y: cy + li as f32 * header_line_h,
                    w: lw + extra,
                    h: header_line_h,
                });
            }
            header_rect = Some(LayoutRect {
                x: cx,
                y: cy,
                w: header_line_rects.iter().map(|r| r.w).fold(0.0f32, f32::max),
                h: n_lines as f32 * header_line_h,
            });

            if let Some(ref status) = pb.input.emoji_status {
                let target_sz = pb.status_sz.round().max(8.0) as u32;
                if let Ok(resized) = resize_rgba(
                    &status.image,
                    None,
                    target_sz,
                    target_sz,
                    ResizeAlg::Convolution(FirFilterType::CatmullRom),
                ) {
                    let status_img = if status.needs_repainting {
                        repaint_if_alpha_mask(&resized, accent).unwrap_or(resized)
                    } else {
                        resized
                    };
                    if let Some(status_pm) = straight_rgba_to_pixmap(&status_img) {
                        let last_w = pb.header_line_widths.last().copied().unwrap_or(0.0);
                        let sx = (cx + last_w + pb.status_gap).round() as i32;
                        let sy = (last_top + (header_line_h - pb.status_sz) * 0.5).round() as i32;
                        pixmap.draw_pixmap(
                            sx,
                            sy,
                            status_pm.as_ref(),
                            &PixmapPaint::default(),
                            Transform::identity(),
                            None,
                        );
                    }
                }
            }

            if let Some(ref badge_b) = pb.badge_buf {
                let pill_w = pb.badge_w;
                let pill_h = pb.badge_pill_h;
                let right_x = bx + bw - bubble_pad_x - pill_w;
                let center_dy = (header_line_h - pill_h) * 0.5;
                let (pill_x, pill_y) = match pb.badge_placement {
                    BadgePlacement::InlineFirstLine => (right_x, cy + center_dy),
                    BadgePlacement::InlineLastLine => (right_x, last_top + center_dy),
                    BadgePlacement::SubRow => (cx, last_top + header_line_h + 1.5 * s),
                };
                let rad = pill_h * 0.5;
                if let Some(pill_path) =
                    rounded_rect_path(pill_x, pill_y, pill_w, pill_h, rad, rad, rad, rad)
                {
                    let [r8, g8, b8, a8] = pb.badge_bg_rgba;
                    let mut pp = Paint::default();
                    pp.set_color_rgba8(r8, g8, b8, a8);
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
                    pixmap,
                    font_system,
                    swash_cache,
                    badge_b,
                    pill_x + metrics.badge_pad_x * s,
                    pill_y + metrics.badge_pad_y * s,
                    s,
                    &[],
                    &mut emoji_pixmap_cache,
                );
                badge_rect = Some(LayoutRect {
                    x: pill_x,
                    y: pill_y,
                    w: pill_w,
                    h: pill_h,
                });
            }

            if metrics.wrap_header {
                let wrapped =
                    pb.header_line_widths.len() > 1 || pb.badge_placement == BadgePlacement::SubRow;
                let direct_body = followed_by_plain_body(pb.input, pb.body_buf.is_some());
                let gap = header_bottom_gap(wrapped, direct_body, s);
                // Полупрозрачный разделитель между перенесенной шапкой и текстом цитаты.
                if wrapped && direct_body {
                    let sep_top = cy + pb.header_total_h;
                    let line_h = (1.0 * s).round().max(1.0);
                    let sep_y = sep_top + (gap - line_h) * 0.5;
                    if let Some(hair) =
                        tiny_skia::Rect::from_xywh(cx, sep_y, bw - 2.0 * bubble_pad_x, line_h)
                    {
                        let mut hp = Paint::default();
                        hp.set_color_rgba8(255, 255, 255, 24);
                        hp.anti_alias = true;
                        pixmap.fill_rect(hair, &hp, Transform::identity(), None);
                    }
                }
                cy += pb.header_total_h + gap;
            } else {
                cy += header_line_h + 1.5 * s;
            }
        }

        let mut reply_rect = None;
        if let (Some(rep), Some(ra), Some(rt)) = (
            pb.input.reply.as_ref(),
            pb.reply_author_buf.as_ref(),
            pb.reply_text_buf.as_ref(),
        ) {
            let (rr, rg, rb) = author_color_rgb(rep.author_id);
            let box_w = bw - 2.0 * bubble_pad_x;
            let box_h = pb.reply_h;
            let rad = 8.0 * s;
            if let Some(rbox) = rounded_rect_path(cx, cy, box_w, box_h, rad, rad, rad, rad) {
                let mut rp = Paint::default();
                rp.set_color_rgba8(rr, rg, rb, 28);
                rp.anti_alias = true;
                pixmap.fill_path(&rbox, &rp, FillRule::Winding, Transform::identity(), None);
            }
            fill_clipped_accent_bar(
                pixmap,
                cx,
                cy,
                box_w,
                box_h,
                rad,
                3.5 * s,
                (rr, rg, rb, 238),
            );
            draw_text_buffer(
                pixmap,
                font_system,
                swash_cache,
                ra,
                cx + 10.0 * s,
                cy + 3.0 * s,
                s,
                &[],
                &mut emoji_pixmap_cache,
            );
            draw_text_buffer(
                pixmap,
                font_system,
                swash_cache,
                rt,
                cx + 10.0 * s,
                cy + 3.0 * s + reply_line_h,
                s,
                &pb.inline_assets,
                &mut emoji_pixmap_cache,
            );
            reply_rect = Some(LayoutRect {
                x: cx,
                y: cy,
                w: box_w,
                h: box_h,
            });
            cy += box_h + 4.0 * s;
        }

        let mut media_rect = None;
        if let Some(ref album_pm) = pb.album_pixmap {
            pixmap.draw_pixmap(
                cx.round() as i32,
                cy.round() as i32,
                album_pm.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
            if let Some(ref ov) = pb.album_overflow_buf {
                let ov_w = measure_buffer_width(ov);
                let tile_cx = cx + album_pm.width() as f32 * 0.75;
                let tile_cy = cy + album_pm.height() as f32 * 0.75;
                draw_text_buffer(
                    pixmap,
                    font_system,
                    swash_cache,
                    ov,
                    tile_cx - ov_w * 0.5,
                    tile_cy - 13.0 * s,
                    s,
                    &[],
                    &mut emoji_pixmap_cache,
                );
            }
            media_rect = Some(LayoutRect {
                x: cx,
                y: cy,
                w: album_pm.width() as f32,
                h: album_pm.height() as f32,
            });
            cy += pb.album_h
                + if pb.body_buf.is_some() || pb.partial_quote_buf.is_some() {
                    5.0 * s
                } else {
                    1.0 * s
                };
        }

        if let Some(ref media_rgba) = pb.media_img {
            if let Some(media_pm) = straight_rgba_to_pixmap(media_rgba) {
                let mw = media_pm.width();
                let mh = media_pm.height();
                if pb.input.media_kind == QuoteMediaKind::Sticker {
                    pixmap.draw_pixmap(
                        cx.round() as i32,
                        cy.round() as i32,
                        media_pm.as_ref(),
                        &PixmapPaint::default(),
                        Transform::identity(),
                        None,
                    );
                } else {
                    let rad = 10.0 * s;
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
                if pb.input.media_kind == QuoteMediaKind::Gif {
                    let gif_font_size = 10.5 * s;
                    let gif_line_h = 13.0 * s;
                    let mut gif_buf =
                        Buffer::new(font_system, Metrics::new(gif_font_size, gif_line_h));
                    gif_buf.set_wrap(Wrap::None);
                    gif_buf.set_size(Some(mw as f32), Some(gif_line_h * 1.2));
                    let gif_attrs = Attrs::new()
                        .family(Family::Name("Noto Sans"))
                        .weight(Weight::BOLD)
                        .color(CtColor::rgba(255, 255, 255, 245));
                    gif_buf.set_text("GIF", &gif_attrs, Shaping::Advanced, None);
                    gif_buf.shape_until_scroll(font_system, false);
                    let text_w = measure_buffer_width(&gif_buf);
                    let pill_w = text_w + 12.0 * s;
                    let pill_h = 16.0 * s;
                    if mw as f32 >= pill_w + 14.0 * s && mh as f32 >= pill_h + 14.0 * s {
                        let px = cx + 7.0 * s;
                        let py = cy + 7.0 * s;
                        let rad = pill_h * 0.5;
                        if let Some(pill_path) =
                            rounded_rect_path(px, py, pill_w, pill_h, rad, rad, rad, rad)
                        {
                            let mut bg_paint = Paint::default();
                            bg_paint.set_color_rgba8(14, 14, 22, 188);
                            bg_paint.anti_alias = true;
                            pixmap.fill_path(
                                &pill_path,
                                &bg_paint,
                                FillRule::Winding,
                                Transform::identity(),
                                None,
                            );
                            let mut border_paint = Paint::default();
                            border_paint.set_color_rgba8(255, 255, 255, 52);
                            border_paint.anti_alias = true;
                            pixmap.stroke_path(
                                &pill_path,
                                &border_paint,
                                &Stroke {
                                    width: (1.0 * s).max(1.0),
                                    ..Stroke::default()
                                },
                                Transform::identity(),
                                None,
                            );
                            let tx = px + (pill_w - text_w) * 0.5;
                            let ty = py + (pill_h - gif_line_h) * 0.5;
                            draw_text_buffer(
                                pixmap,
                                font_system,
                                swash_cache,
                                &gif_buf,
                                tx,
                                ty,
                                s,
                                &[],
                                &mut emoji_pixmap_cache,
                            );
                        }
                    }
                }
                media_rect = Some(LayoutRect {
                    x: cx,
                    y: cy,
                    w: mw as f32,
                    h: mh as f32,
                });
            }
            cy += pb.media_h
                + if pb.body_buf.is_some() || pb.partial_quote_buf.is_some() {
                    5.0 * s
                } else {
                    1.0 * s
                };
        }

        if let Some(ref spec) = pb.special {
            let inner_w = bw - 2.0 * bubble_pad_x;
            draw_special_card(
                pixmap,
                font_system,
                swash_cache,
                spec,
                cx,
                cy,
                inner_w,
                s,
                accent,
                pb.input.media_rgba.as_deref(),
                &pb.inline_assets,
                &mut emoji_pixmap_cache,
            );
            media_rect = Some(LayoutRect {
                x: cx,
                y: cy,
                w: inner_w,
                h: pb.special_h,
            });
            cy += pb.special_h
                + if pb.body_buf.is_some() || pb.partial_quote_buf.is_some() {
                    5.0 * s
                } else {
                    1.0 * s
                };
        }

        let mut partial_quote_rect = None;
        if let Some(ref qb) = pb.partial_quote_buf {
            let box_w = bw - 2.0 * bubble_pad_x;
            let box_h = pb.partial_quote_h;
            let rad = 8.0 * s;
            if let Some(qbox) = rounded_rect_path(cx, cy, box_w, box_h, rad, rad, rad, rad) {
                let mut fill = Paint::default();
                fill.set_color_rgba8(accent.0, accent.1, accent.2, 34);
                fill.anti_alias = true;
                pixmap.fill_path(&qbox, &fill, FillRule::Winding, Transform::identity(), None);
                let mut rim = Paint::default();
                rim.set_color_rgba8(accent.0, accent.1, accent.2, 72);
                rim.anti_alias = true;
                pixmap.stroke_path(
                    &qbox,
                    &rim,
                    &Stroke {
                        width: (1.0 * s).max(1.0),
                        ..Stroke::default()
                    },
                    Transform::identity(),
                    None,
                );
            }
            fill_clipped_accent_bar(
                pixmap,
                cx,
                cy,
                box_w,
                box_h,
                rad,
                3.5 * s,
                (accent.0, accent.1, accent.2, 245),
            );
            let qmx = cx + box_w - 13.0 * s;
            let qmy = cy + 6.0 * s;
            let mut qmp = Paint::default();
            qmp.set_color_rgba8(accent.0, accent.1, accent.2, 185);
            qmp.anti_alias = true;
            for dx in [0.0f32, 4.5 * s] {
                if let Some(mark) = rounded_rect_path(qmx + dx, qmy, 2.4 * s, 6.2 * s, s, s, s, s) {
                    pixmap.fill_path(&mark, &qmp, FillRule::Winding, Transform::identity(), None);
                }
            }
            draw_text_buffer(
                pixmap,
                font_system,
                swash_cache,
                qb,
                cx + 12.0 * s,
                cy + 4.5 * s,
                s,
                &pb.inline_assets,
                &mut emoji_pixmap_cache,
            );
            partial_quote_rect = Some(LayoutRect {
                x: cx,
                y: cy,
                w: box_w,
                h: box_h,
            });
            cy += box_h + 4.0 * s;
        }

        let mut body_rect = None;
        if let Some(ref bb) = pb.body_buf {
            draw_text_buffer(
                pixmap,
                font_system,
                swash_cache,
                bb,
                cx,
                cy,
                s,
                &pb.inline_assets,
                &mut emoji_pixmap_cache,
            );
            body_rect = Some(LayoutRect {
                x: cx,
                y: cy,
                w: pb.body_w,
                h: pb.body_h,
            });
        }

        // WCAG 2.1 worst-case contrast against light/dark wallpapers
        let glass_stops: &[[u8; 4]] = match job.style {
            QuoteBubbleStyle::Glass => &[[44, 40, 68, 238], [23, 22, 38, 247]],
            QuoteBubbleStyle::Classic => &[[31, 36, 51, 252]],
        };
        let mut text_colors: Vec<Rgb> = Vec::new();
        if body_rect.is_some() {
            text_colors.push((244, 244, 250));
        }
        if header_rect.is_some() {
            text_colors.push(accent);
        }
        if text_colors.is_empty() {
            text_colors.push((244, 244, 250));
        }
        let bg_l: Vec<Rgb> = glass_stops
            .iter()
            .map(|g| composite_over(*g, light_wp))
            .collect();
        let bg_d: Vec<Rgb> = glass_stops
            .iter()
            .map(|g| composite_over(*g, dark_wp))
            .collect();

        inspections.push(QuoteBubbleInspection {
            is_service: false,
            bubble_rect: LayoutRect {
                x: bx,
                y: by,
                w: bw,
                h: bh,
            },
            avatar_rect,
            header_rect,
            header_line_rects,
            badge_rect,
            topic_rect,
            reply_rect,
            media_rect,
            partial_quote_rect,
            body_rect,
            body_lines: pb.body_lines,
            min_contrast_on_light: worst_contrast(&text_colors, &bg_l),
            min_contrast_on_dark: worst_contrast(&text_colors, &bg_d),
        });
    }
}
