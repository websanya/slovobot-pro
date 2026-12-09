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
    Color, FillRule, GradientStop, LinearGradient, Mask, Paint, PathBuilder, Pixmap, PixmapPaint,
    Point, SpreadMode, Stroke, Transform,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::error::{AppError, AppResult};
use crate::features::text::is_emoji_grapheme;
use crate::render::cards::{
    compose_album_collage, draw_audio_badge, draw_document_badge, draw_location_map,
    draw_video_note_circle, draw_voice_waveform, format_file_size, format_media_duration,
    paint_backdrop, rounded_rect_path,
};
use crate::render::encode::{
    div_255, pixmap_to_straight_rgba, resize_rgba, straight_rgba_to_pixmap,
};
use crate::render::smart_crop::focal_crop_rect;
use crate::render::{
    QuoteBubbleInput, QuoteBubbleStyle, QuoteEntity, QuoteEntityKind, QuoteOutputFormat,
    QuoteRenderJob, QuoteSpecialCard,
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

struct PreparedPollOption {
    label_buf: Buffer,
    pct_buf: Buffer,
    pct_w: f32,
    fraction: f32,
    row_h: f32,
}

enum PreparedSpecial {
    Service {
        text_buf: Buffer,
        pill_w: f32,
        pill_h: f32,
    },
    Poll {
        tag_buf: Buffer,
        question_buf: Buffer,
        question_h: f32,
        options: Vec<PreparedPollOption>,
        footer_buf: Buffer,
        card_w: f32,
        card_h: f32,
    },
    Voice {
        dur_buf: Buffer,
        seed: u64,
        card_w: f32,
        card_h: f32,
    },
    Audio {
        title_buf: Buffer,
        sub_buf: Buffer,
        card_w: f32,
        card_h: f32,
    },
    VideoNote {
        dur_buf: Buffer,
        dur_w: f32,
        diameter: f32,
    },
    Contact {
        name_buf: Buffer,
        phone_buf: Buffer,
        contact_name: String,
        card_w: f32,
        card_h: f32,
    },
    Location {
        title_buf: Buffer,
        sub_buf: Option<Buffer>,
        map_w: f32,
        map_h: f32,
        card_h: f32,
    },
    Document {
        ext_buf: Buffer,
        ext_w: f32,
        name_buf: Buffer,
        size_buf: Buffer,
        card_w: f32,
        card_h: f32,
    },
    Banner {
        tag_buf: Buffer,
        title_buf: Buffer,
        sub_buf: Buffer,
        card_w: f32,
        card_h: f32,
    },
}

struct PreparedBubble<'a> {
    input: &'a QuoteBubbleInput,
    is_service: bool,
    is_last_in_group: bool,
    topic_buf: Option<Buffer>,
    topic_w: f32,
    header_buf: Option<Buffer>,
    badge_buf: Option<Buffer>,
    badge_w: f32,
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
    inline_assets: Vec<Arc<RgbaImage>>,
    bubble_w: f32,
    bubble_h: f32,
    y_offset: f32,
}

pub fn paint_quote(job: &QuoteRenderJob) -> AppResult<RgbaImage> {
    let s = job.scale.clamp(1.0, 4.0);
    let mut lease = WorkerLease::acquire();
    let (font_system, swash_cache) = lease.parts_mut();

    let canvas_pad = (14.0 * s).round();
    let avatar_size = (42.0 * s).round();
    let avatar_gap = (10.0 * s).round();
    let bubble_pad_x = (14.0 * s).round();
    let bubble_pad_y = (10.0 * s).round();
    let max_bubble_w = (368.0 * s).round();
    let min_bubble_w = (128.0 * s).round();
    let max_content_w = max_bubble_w - 2.0 * bubble_pad_x;
    let group_gap_same = (5.0 * s).round();
    let group_gap_diff = (12.0 * s).round();

    let topic_font_size = 11.5 * s;
    let topic_line_h = 16.0 * s;
    let header_font_size = 14.5 * s;
    let header_line_h = 20.0 * s;
    let badge_font_size = 11.5 * s;
    let badge_line_h = 16.0 * s;
    let body_font_size = 15.0 * s;
    let body_line_h = 21.5 * s;
    let reply_font_size = 13.0 * s;
    let reply_line_h = 17.5 * s;
    let meta_font_size = 12.0 * s;
    let meta_line_h = 16.5 * s;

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

        // Fast-path centered service pill (no avatar, no normal bubble chrome)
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
                is_last_in_group: true,
                topic_buf: None,
                topic_w: 0.0,
                header_buf: None,
                badge_buf: None,
                badge_w: 0.0,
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
                inline_assets,
                bubble_w: pill_w,
                bubble_h: pill_h,
                y_offset: cur_y,
            });
            cur_y += pill_h;
            continue;
        }

        let mut inline_assets: Vec<Arc<RgbaImage>> = Vec::new();
        let mut content_w = 0.0f32;
        let mut content_h = 0.0f32;

        // 0. Optional Forum topic pill (# Тема) on first bubble
        let (topic_buf, topic_w) = if is_first
            && job.show_topic_badge
            && let Some(tname) = msg.topic_name.as_deref().filter(|t| !t.trim().is_empty())
        {
            let label = format!("# {}", truncate_single_line(tname, 30));
            let mut tb = Buffer::new(font_system, Metrics::new(topic_font_size, topic_line_h));
            tb.set_wrap(Wrap::None);
            tb.set_size(Some(max_content_w), Some(topic_line_h));
            let col = CtColor::rgba(198, 186, 255, 245);
            let spans = build_plain_emoji_spans(
                &label,
                STYLE_BOLD,
                col,
                &job.twemoji_map,
                &mut inline_assets,
            );
            let refs: Vec<(&str, Attrs<'_>)> = spans
                .iter()
                .map(|(t, st, c, a)| (t.as_str(), attrs_from_style(*st, *c, *a)))
                .collect();
            let def = Attrs::new()
                .family(Family::Name("Noto Sans"))
                .weight(Weight::MEDIUM)
                .color(col);
            tb.set_rich_text(refs, &def, Shaping::Advanced, None);
            tb.shape_until_scroll(font_system, false);
            let tw = (measure_buffer_width(&tb) + 14.0 * s).min(max_content_w);
            content_w = content_w.max(tw);
            content_h += topic_line_h + 7.0 * s;
            (Some(tb), tw)
        } else {
            (None, 0.0)
        };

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
                        .color(CtColor::rgba(206, 198, 232, 238));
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
            let rt_color = CtColor::rgba(202, 198, 220, 238);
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

        // 3a. Media album collage (2..=10 items grouped by media_group_id)
        let is_video_note = matches!(msg.special, Some(QuoteSpecialCard::VideoNote { .. }));
        let (album_pixmap, album_overflow_buf, album_h) = if msg.album_media.len() >= 2 {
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
            content_h += ah
                + if !msg.text.is_empty() || msg.quoted_fragment.is_some() {
                    8.0 * s
                } else {
                    2.0 * s
                };
            (Some(pm), ov_buf, ah)
        } else {
            (None, None, 0.0)
        };

        // 3b. Single embedded media (/q m) — skipped for VideoNote (which draws its own circular frame)
        let (media_img, media_h) = if album_pixmap.is_none()
            && !is_video_note
            && let Some(ref raw_media) = msg.media_rgba
        {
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
                + if !msg.text.is_empty() || msg.quoted_fragment.is_some() {
                    8.0 * s
                } else {
                    2.0 * s
                };
            (Some(resized), mh as f32)
        } else {
            (None, 0.0)
        };

        // 3c. Special rich card (Poll, Voice, Audio, VideoNote, Contact, Location, Document, Giveaway, Story)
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
                    8.0 * s
                } else {
                    2.0 * s
                };
            (Some(prepared_spec), sh)
        } else {
            (None, 0.0)
        };

        // 4a. Framed Partial Quote (TextQuote from Telegram's highlighted reply)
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
            let qh = lines as f32 * body_line_h + 14.0 * s;
            content_w = content_w.max(qw.min(max_content_w));
            content_h += qh + if !msg.text.is_empty() { 6.0 * s } else { 0.0 };
            (Some(qb), qh)
        } else {
            (None, 0.0)
        };

        // 4b. Rich message body with UTF-16 Telegram entities + inline Twemoji/CustomEmoji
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
            is_service: false,
            is_last_in_group: is_last,
            topic_buf,
            topic_w,
            header_buf,
            badge_buf,
            badge_w,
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
            inline_assets,
            bubble_w,
            bubble_h,
            y_offset: cur_y,
        });

        cur_y += bubble_h;
    }

    let has_non_service = prepared.iter().any(|b| !b.is_service);
    let max_bw = prepared
        .iter()
        .map(|b| b.bubble_w)
        .fold(min_bubble_w, f32::max);
    let total_w = if has_non_service {
        (canvas_pad * 2.0 + avatar_size + avatar_gap + max_bw).ceil() as u32
    } else {
        (canvas_pad * 2.0 + max_bw).ceil() as u32
    };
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

    let bubble_x = if has_non_service {
        canvas_pad + avatar_size + avatar_gap
    } else {
        canvas_pad
    };
    let mut emoji_pixmap_cache: HashMap<(usize, u32), Option<Pixmap>> = HashMap::new();

    for pb in &prepared {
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
                    &mut pixmap,
                    font_system,
                    swash_cache,
                    text_buf,
                    px + 12.0 * s,
                    py + 6.0 * s,
                    s,
                    &pb.inline_assets,
                    &mut emoji_pixmap_cache,
                );
            }
            continue;
        }

        let bx = bubble_x;
        let by = pb.y_offset;
        let bw = pb.bubble_w;
        let bh = pb.bubble_h;
        let accent = author_color_rgb(pb.input.sender_id);

        // 1. Bubble surface (Glass vs Classic)
        let r_tl = 16.0 * s;
        let r_tr = 16.0 * s;
        let r_br = 16.0 * s;
        let r_bl = if pb.is_last_in_group {
            5.0 * s
        } else {
            14.0 * s
        };

        draw_bubble_chrome(
            &mut pixmap,
            bx,
            by,
            bw,
            bh,
            r_tl,
            r_tr,
            r_br,
            r_bl,
            s,
            job.style,
        );

        // 2. Bottom-aligned circular avatar on the last bubble of each author group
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

        // 3. Inner bubble content cursor
        let cx = bx + bubble_pad_x;
        let mut cy = by + bubble_pad_y;

        // 3a. Optional Forum topic pill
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
                &mut pixmap,
                font_system,
                swash_cache,
                tb,
                cx + 7.0 * s,
                cy + 1.5 * s,
                s,
                &pb.inline_assets,
                &mut emoji_pixmap_cache,
            );
            cy += topic_line_h + 7.0 * s;
        }

        // 3b. Author header & role badge pill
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
                    pp.set_color_rgba8(255, 255, 255, 28);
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

        // 3c. Reply preview bar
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
                rp.set_color_rgba8(rr, rg, rb, 28);
                rp.anti_alias = true;
                pixmap.fill_path(&rbox, &rp, FillRule::Winding, Transform::identity(), None);
            }
            if let Some(bar) = rounded_rect_path(cx, cy, 3.5 * s, box_h, 2.0 * s, 0.0, 0.0, 2.0 * s)
            {
                let mut bp = Paint::default();
                bp.set_color_rgba8(rr, rg, rb, 238);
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

        // 3d. Album collage grid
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
                    &mut pixmap,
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
            cy += pb.album_h
                + if pb.body_buf.is_some() || pb.partial_quote_buf.is_some() {
                    8.0 * s
                } else {
                    2.0 * s
                };
        }

        // 3e. Single embedded media (/q m)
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
                + if pb.body_buf.is_some() || pb.partial_quote_buf.is_some() {
                    8.0 * s
                } else {
                    2.0 * s
                };
        }

        // 3f. Rich special card (Poll, Voice, Audio, VideoNote, Contact, Location, Document, Giveaway, Story)
        if let Some(ref spec) = pb.special {
            let inner_w = bw - 2.0 * bubble_pad_x;
            draw_special_card(
                &mut pixmap,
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
            cy += pb.special_h
                + if pb.body_buf.is_some() || pb.partial_quote_buf.is_some() {
                    8.0 * s
                } else {
                    2.0 * s
                };
        }

        // 3g. Framed Partial Quote (highlighted Telegram quote block)
        if let Some(ref qb) = pb.partial_quote_buf {
            let box_w = bw - 2.0 * bubble_pad_x;
            let box_h = pb.partial_quote_h;
            let rad = 9.0 * s;
            if let Some(qbox) = rounded_rect_path(cx, cy, box_w, box_h, rad, rad, rad, rad) {
                let mut fill = Paint::default();
                fill.set_color_rgba8(accent.0, accent.1, accent.2, 34);
                fill.anti_alias = true;
                pixmap.fill_path(&qbox, &fill, FillRule::Winding, Transform::identity(), None);

                let mut rim = Paint::default();
                rim.set_color_rgba8(accent.0, accent.1, accent.2, 92);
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
            if let Some(bar) =
                rounded_rect_path(cx, cy, 3.8 * s, box_h, rad * 0.5, 0.0, 0.0, rad * 0.5)
            {
                let mut bp = Paint::default();
                bp.set_color_rgba8(accent.0, accent.1, accent.2, 245);
                bp.anti_alias = true;
                pixmap.fill_path(&bar, &bp, FillRule::Winding, Transform::identity(), None);
            }
            // Small decorative double-quote bars in top-right corner of the quote frame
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
                &mut pixmap,
                font_system,
                swash_cache,
                qb,
                cx + 12.0 * s,
                cy + 7.0 * s,
                s,
                &pb.inline_assets,
                &mut emoji_pixmap_cache,
            );
            cy += box_h + 6.0 * s;
        }

        // 3h. Message body (3-pass rich text + inline Twemoji & CustomEmoji)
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

    // Optional decorative backdrop composition for `/q i` (BackdropPhoto) and `/q s` (9:16 StoryPhoto)
    match job.output_format {
        QuoteOutputFormat::BackdropPhoto { backdrop } => {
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
            Ok(pixmap_to_straight_rgba(&composed))
        }
        QuoteOutputFormat::StoryPhoto { backdrop } => {
            const STORY_W: u32 = 1080;
            const STORY_H: u32 = 1920;
            let mut composed = Pixmap::new(STORY_W, STORY_H)
                .ok_or_else(|| AppError::Render("invalid story pixmap".to_owned()))?;
            paint_backdrop(&mut composed, backdrop);

            let straight_quote = pixmap_to_straight_rgba(&pixmap);
            let max_qw = 960.0f32;
            let max_qh = 1580.0f32;
            let scale_fit = (max_qw / straight_quote.width().max(1) as f32)
                .min(max_qh / straight_quote.height().max(1) as f32)
                .min(2.2);
            let dw = ((straight_quote.width() as f32 * scale_fit).round() as u32).clamp(1, STORY_W);
            let dh =
                ((straight_quote.height() as f32 * scale_fit).round() as u32).clamp(1, STORY_H);
            let resized = resize_rgba(
                &straight_quote,
                None,
                dw,
                dh,
                ResizeAlg::Convolution(FirFilterType::Lanczos3),
            )?;
            if let Some(qpm) = straight_rgba_to_pixmap(&resized) {
                let ox = ((STORY_W - dw) / 2) as i32;
                let oy = ((STORY_H - dh) / 2) as i32;
                composed.draw_pixmap(
                    ox,
                    oy,
                    qpm.as_ref(),
                    &PixmapPaint::default(),
                    Transform::identity(),
                    None,
                );
            }
            Ok(pixmap_to_straight_rgba(&composed))
        }
        QuoteOutputFormat::PngImage | QuoteOutputFormat::WebpSticker { .. } => {
            Ok(pixmap_to_straight_rgba(&pixmap))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_bubble_chrome(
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
fn prepare_special_card(
    font_system: &mut FontSystem,
    spec: &QuoteSpecialCard,
    max_content_w: f32,
    s: f32,
    meta_font_size: f32,
    meta_line_h: f32,
    reply_font_size: f32,
    reply_line_h: f32,
    body_font_size: f32,
    body_line_h: f32,
    twemoji_map: &HashMap<String, Arc<RgbaImage>>,
    inline_assets: &mut Vec<Arc<RgbaImage>>,
) -> PreparedSpecial {
    match spec {
        QuoteSpecialCard::Poll {
            question,
            is_quiz,
            is_closed,
            total_voters,
            options,
        } => {
            let inner_w = (max_content_w - 20.0 * s).max(160.0 * s);
            let tag_str = match (*is_quiz, *is_closed) {
                (true, true) => "ВИКТОРИНА · ЗАВЕРШЕНА",
                (true, false) => "ВИКТОРИНА",
                (false, true) => "ОПРОС · ЗАВЕРШЕН",
                (false, false) => "ОПРОС",
            };
            let tag_buf = make_plain_buffer(
                font_system,
                tag_str,
                10.5 * s,
                14.5 * s,
                inner_w,
                Weight::BOLD,
                CtColor::rgba(190, 182, 232, 225),
                false,
            );
            let mut qb = Buffer::new(font_system, Metrics::new(body_font_size, body_line_h));
            qb.set_wrap(Wrap::WordOrGlyph);
            qb.set_size(Some(inner_w), None);
            let q_col = CtColor::rgba(248, 248, 255, 255);
            let q_spans =
                build_plain_emoji_spans(question, STYLE_BOLD, q_col, twemoji_map, inline_assets);
            let q_refs: Vec<(&str, Attrs<'_>)> = q_spans
                .iter()
                .map(|(t, st, c, a)| (t.as_str(), attrs_from_style(*st, *c, *a)))
                .collect();
            let q_def = Attrs::new()
                .family(Family::Name("Noto Sans"))
                .weight(Weight::BOLD)
                .color(q_col);
            qb.set_rich_text(q_refs, &q_def, Shaping::Advanced, None);
            qb.shape_until_scroll(font_system, false);
            let question_h = qb.layout_runs().count().max(1) as f32 * body_line_h;

            let total_f = (*total_voters).max(1) as f32;
            let mut prep_opts = Vec::new();
            let mut opts_h = 0.0f32;
            for opt in options.iter().take(6) {
                let pct = if *total_voters > 0 {
                    ((opt.voter_count as f32 / total_f) * 100.0).round() as u32
                } else {
                    0
                };
                let pct_str = if *total_voters > 0 {
                    format!("{pct}%")
                } else {
                    "0%".to_owned()
                };
                let pct_buf = make_plain_buffer(
                    font_system,
                    &pct_str,
                    meta_font_size,
                    meta_line_h,
                    44.0 * s,
                    Weight::SEMIBOLD,
                    CtColor::rgba(220, 216, 244, 240),
                    false,
                );
                let pct_w = measure_buffer_width(&pct_buf);
                let opt_label_w = (inner_w - pct_w - 14.0 * s).max(80.0 * s);
                let label_buf = make_plain_buffer(
                    font_system,
                    &truncate_single_line(&opt.text, 44),
                    reply_font_size,
                    reply_line_h,
                    opt_label_w,
                    Weight::NORMAL,
                    CtColor::rgba(240, 240, 250, 248),
                    false,
                );
                let row_h = reply_line_h + 12.0 * s;
                opts_h += row_h + 5.0 * s;
                prep_opts.push(PreparedPollOption {
                    label_buf,
                    pct_buf,
                    pct_w,
                    fraction: if *total_voters > 0 {
                        (opt.voter_count as f32 / total_f).clamp(0.0, 1.0)
                    } else {
                        0.0
                    },
                    row_h,
                });
            }

            let extra = options.len().saturating_sub(6);
            let footer_str = if extra > 0 {
                format!("Голосов: {total_voters} · еще {extra} вар.")
            } else {
                format!("Голосов: {total_voters}")
            };
            let footer_buf = make_plain_buffer(
                font_system,
                &footer_str,
                meta_font_size,
                meta_line_h,
                inner_w,
                Weight::NORMAL,
                CtColor::rgba(176, 174, 204, 225),
                false,
            );
            let card_h = 10.0 * s
                + 14.5 * s
                + 4.0 * s
                + question_h
                + 8.0 * s
                + opts_h
                + meta_line_h
                + 10.0 * s;
            PreparedSpecial::Poll {
                tag_buf,
                question_buf: qb,
                question_h,
                options: prep_opts,
                footer_buf,
                card_w: max_content_w,
                card_h,
            }
        }
        QuoteSpecialCard::Voice {
            duration_secs,
            seed,
        } => {
            let dur_str = format_media_duration(*duration_secs);
            let dur_buf = make_plain_buffer(
                font_system,
                &dur_str,
                meta_font_size,
                meta_line_h,
                80.0 * s,
                Weight::MEDIUM,
                CtColor::rgba(196, 194, 224, 235),
                false,
            );
            let card_w = (248.0 * s).min(max_content_w);
            let card_h = (52.0 * s).round();
            PreparedSpecial::Voice {
                dur_buf,
                seed: *seed,
                card_w,
                card_h,
            }
        }
        QuoteSpecialCard::Audio {
            title,
            performer,
            duration_secs,
        } => {
            let card_w = (276.0 * s).min(max_content_w);
            let text_w = (card_w - 58.0 * s).max(100.0 * s);
            let title_buf = make_plain_buffer(
                font_system,
                &truncate_single_line(title, 34),
                reply_font_size,
                reply_line_h,
                text_w,
                Weight::SEMIBOLD,
                CtColor::rgba(246, 246, 252, 255),
                false,
            );
            let dur = format_media_duration(*duration_secs);
            let sub = match performer.as_deref().filter(|p| !p.trim().is_empty()) {
                Some(perf) => format!("{} · {dur}", truncate_single_line(perf, 26)),
                None => format!("Аудио · {dur}"),
            };
            let sub_buf = make_plain_buffer(
                font_system,
                &sub,
                meta_font_size,
                meta_line_h,
                text_w,
                Weight::NORMAL,
                CtColor::rgba(190, 188, 218, 230),
                false,
            );
            PreparedSpecial::Audio {
                title_buf,
                sub_buf,
                card_w,
                card_h: (54.0 * s).round(),
            }
        }
        QuoteSpecialCard::VideoNote { duration_secs } => {
            let diameter = (156.0 * s).min(max_content_w).round();
            let dur_str = format_media_duration(*duration_secs);
            let dur_buf = make_plain_buffer(
                font_system,
                &dur_str,
                11.0 * s,
                15.0 * s,
                64.0 * s,
                Weight::SEMIBOLD,
                CtColor::rgba(255, 255, 255, 248),
                false,
            );
            let dur_w = measure_buffer_width(&dur_buf);
            PreparedSpecial::VideoNote {
                dur_buf,
                dur_w,
                diameter,
            }
        }
        QuoteSpecialCard::Contact { name, phone } => {
            let card_w = (260.0 * s).min(max_content_w);
            let text_w = (card_w - 60.0 * s).max(90.0 * s);
            let name_buf = make_plain_buffer(
                font_system,
                &truncate_single_line(name, 30),
                reply_font_size,
                reply_line_h,
                text_w,
                Weight::SEMIBOLD,
                CtColor::rgba(246, 246, 252, 255),
                false,
            );
            let phone_buf = make_plain_buffer(
                font_system,
                &truncate_single_line(phone, 24),
                meta_font_size,
                meta_line_h,
                text_w,
                Weight::NORMAL,
                CtColor::rgba(182, 214, 255, 235),
                false,
            );
            PreparedSpecial::Contact {
                name_buf,
                phone_buf,
                contact_name: name.clone(),
                card_w,
                card_h: (54.0 * s).round(),
            }
        }
        QuoteSpecialCard::Location {
            latitude,
            longitude,
            title,
            address,
        } => {
            let map_w = (284.0 * s).min(max_content_w);
            let map_h = (102.0 * s).round();
            let (t_str, sub_opt) = match title.as_deref().filter(|t| !t.trim().is_empty()) {
                Some(t) => (
                    truncate_single_line(t, 36),
                    address
                        .as_deref()
                        .filter(|a| !a.trim().is_empty())
                        .map(|a| truncate_single_line(a, 44)),
                ),
                None => (
                    "Геопозиция".to_owned(),
                    Some(format!("{latitude:.5}, {longitude:.5}")),
                ),
            };
            let title_buf = make_plain_buffer(
                font_system,
                &t_str,
                reply_font_size,
                reply_line_h,
                map_w,
                Weight::SEMIBOLD,
                CtColor::rgba(244, 244, 252, 255),
                false,
            );
            let sub_buf = sub_opt.map(|sub| {
                make_plain_buffer(
                    font_system,
                    &sub,
                    meta_font_size,
                    meta_line_h,
                    map_w,
                    Weight::NORMAL,
                    CtColor::rgba(190, 188, 216, 230),
                    false,
                )
            });
            let card_h =
                map_h + 6.0 * s + reply_line_h + if sub_buf.is_some() { meta_line_h } else { 0.0 };
            PreparedSpecial::Location {
                title_buf,
                sub_buf,
                map_w,
                map_h,
                card_h,
            }
        }
        QuoteSpecialCard::Document {
            file_name,
            size_bytes,
            mime,
        } => {
            let card_w = (280.0 * s).min(max_content_w);
            let text_w = (card_w - 60.0 * s).max(100.0 * s);
            let ext = file_name
                .rsplit_once('.')
                .map(|(_, e)| e.to_uppercase())
                .filter(|e| !e.is_empty() && e.len() <= 4)
                .unwrap_or_else(|| "FILE".to_owned());
            let ext_buf = make_plain_buffer(
                font_system,
                &ext,
                10.0 * s,
                14.0 * s,
                36.0 * s,
                Weight::BOLD,
                CtColor::rgba(255, 255, 255, 250),
                false,
            );
            let ext_w = measure_buffer_width(&ext_buf);
            let name_buf = make_plain_buffer(
                font_system,
                &truncate_single_line(file_name, 32),
                reply_font_size,
                reply_line_h,
                text_w,
                Weight::SEMIBOLD,
                CtColor::rgba(246, 246, 252, 255),
                false,
            );
            let size_label = match mime.as_deref() {
                Some(m) if *size_bytes > 0 => format!("{} · {}", format_file_size(*size_bytes), m),
                _ if *size_bytes > 0 => format_file_size(*size_bytes),
                Some(m) => m.to_owned(),
                None => "Документ".to_owned(),
            };
            let size_buf = make_plain_buffer(
                font_system,
                &truncate_single_line(&size_label, 34),
                meta_font_size,
                meta_line_h,
                text_w,
                Weight::NORMAL,
                CtColor::rgba(190, 188, 218, 230),
                false,
            );
            PreparedSpecial::Document {
                ext_buf,
                ext_w,
                name_buf,
                size_buf,
                card_w,
                card_h: (56.0 * s).round(),
            }
        }
        QuoteSpecialCard::Giveaway { title, subtitle } => {
            let card_w = (284.0 * s).min(max_content_w);
            let text_w = (card_w - 20.0 * s).max(120.0 * s);
            let tag_buf = make_plain_buffer(
                font_system,
                "РОЗЫГРЫШ TELEGRAM",
                10.5 * s,
                14.5 * s,
                text_w,
                Weight::BOLD,
                CtColor::rgba(255, 214, 110, 245),
                false,
            );
            let title_buf = make_plain_buffer(
                font_system,
                &truncate_single_line(title, 36),
                reply_font_size,
                reply_line_h,
                text_w,
                Weight::SEMIBOLD,
                CtColor::rgba(248, 248, 255, 255),
                false,
            );
            let sub_buf = make_plain_buffer(
                font_system,
                &truncate_single_line(subtitle, 44),
                meta_font_size,
                meta_line_h,
                text_w,
                Weight::NORMAL,
                CtColor::rgba(202, 198, 228, 235),
                false,
            );
            PreparedSpecial::Banner {
                tag_buf,
                title_buf,
                sub_buf,
                card_w,
                card_h: (66.0 * s).round(),
            }
        }
        QuoteSpecialCard::Story { chat_title } => {
            let card_w = (264.0 * s).min(max_content_w);
            let text_w = (card_w - 20.0 * s).max(120.0 * s);
            let tag_buf = make_plain_buffer(
                font_system,
                "ИСТОРИЯ TELEGRAM",
                10.5 * s,
                14.5 * s,
                text_w,
                Weight::BOLD,
                CtColor::rgba(130, 214, 255, 245),
                false,
            );
            let title_buf = make_plain_buffer(
                font_system,
                &truncate_single_line(chat_title, 32),
                reply_font_size,
                reply_line_h,
                text_w,
                Weight::SEMIBOLD,
                CtColor::rgba(248, 248, 255, 255),
                false,
            );
            let sub_buf = make_plain_buffer(
                font_system,
                "Пересланная история",
                meta_font_size,
                meta_line_h,
                text_w,
                Weight::NORMAL,
                CtColor::rgba(196, 194, 224, 230),
                false,
            );
            PreparedSpecial::Banner {
                tag_buf,
                title_buf,
                sub_buf,
                card_w,
                card_h: (66.0 * s).round(),
            }
        }
        QuoteSpecialCard::Service { text } => {
            let tb = make_plain_buffer(
                font_system,
                text,
                reply_font_size,
                reply_line_h,
                max_content_w,
                Weight::MEDIUM,
                CtColor::rgba(232, 232, 246, 242),
                true,
            );
            PreparedSpecial::Service {
                pill_w: measure_buffer_width(&tb) + 20.0 * s,
                pill_h: reply_line_h + 12.0 * s,
                text_buf: tb,
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_special_card(
    pixmap: &mut Pixmap,
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    spec: &PreparedSpecial,
    x: f32,
    y: f32,
    avail_w: f32,
    s: f32,
    accent: (u8, u8, u8),
    thumb: Option<&RgbaImage>,
    inline_assets: &[Arc<RgbaImage>],
    emoji_pixmap_cache: &mut HashMap<(usize, u32), Option<Pixmap>>,
) {
    let draw_subcard = |pm: &mut Pixmap, cx: f32, cy: f32, cw: f32, ch: f32| {
        let rad = 10.0 * s;
        if let Some(p) = rounded_rect_path(cx, cy, cw, ch, rad, rad, rad, rad) {
            let mut fill = Paint::default();
            fill.set_color_rgba8(255, 255, 255, 16);
            fill.anti_alias = true;
            pm.fill_path(&p, &fill, FillRule::Winding, Transform::identity(), None);
            let mut rim = Paint::default();
            rim.set_color_rgba8(255, 255, 255, 30);
            rim.anti_alias = true;
            pm.stroke_path(
                &p,
                &rim,
                &Stroke {
                    width: (0.9 * s).max(1.0),
                    ..Stroke::default()
                },
                Transform::identity(),
                None,
            );
        }
    };

    match spec {
        PreparedSpecial::Poll {
            tag_buf,
            question_buf,
            question_h,
            options,
            footer_buf,
            card_h,
            ..
        } => {
            draw_subcard(pixmap, x, y, avail_w, *card_h);
            let ix = x + 10.0 * s;
            let iw = (avail_w - 20.0 * s).max(60.0 * s);
            let mut iy = y + 9.0 * s;
            draw_text_buffer(
                pixmap,
                font_system,
                swash_cache,
                tag_buf,
                ix,
                iy,
                s,
                &[],
                emoji_pixmap_cache,
            );
            iy += 14.5 * s + 4.0 * s;
            draw_text_buffer(
                pixmap,
                font_system,
                swash_cache,
                question_buf,
                ix,
                iy,
                s,
                inline_assets,
                emoji_pixmap_cache,
            );
            iy += *question_h + 8.0 * s;

            for opt in options {
                draw_text_buffer(
                    pixmap,
                    font_system,
                    swash_cache,
                    &opt.label_buf,
                    ix,
                    iy,
                    s,
                    &[],
                    emoji_pixmap_cache,
                );
                draw_text_buffer(
                    pixmap,
                    font_system,
                    swash_cache,
                    &opt.pct_buf,
                    ix + iw - opt.pct_w,
                    iy + 1.0 * s,
                    s,
                    &[],
                    emoji_pixmap_cache,
                );
                let bar_y = iy + 19.5 * s;
                let bar_h = 5.5 * s;
                let r = bar_h * 0.5;
                if let Some(track) = rounded_rect_path(ix, bar_y, iw, bar_h, r, r, r, r) {
                    let mut tp = Paint::default();
                    tp.set_color_rgba8(255, 255, 255, 24);
                    tp.anti_alias = true;
                    pixmap.fill_path(&track, &tp, FillRule::Winding, Transform::identity(), None);
                }
                let fill_w =
                    (iw * opt.fraction).max(if opt.fraction > 0.0 { 6.0 * s } else { 0.0 });
                if fill_w > 0.0
                    && let Some(fill_p) = rounded_rect_path(ix, bar_y, fill_w, bar_h, r, r, r, r)
                {
                    let mut fp = Paint::default();
                    fp.set_color_rgba8(accent.0, accent.1, accent.2, 230);
                    fp.anti_alias = true;
                    pixmap.fill_path(&fill_p, &fp, FillRule::Winding, Transform::identity(), None);
                }
                iy += opt.row_h + 5.0 * s;
            }
            draw_text_buffer(
                pixmap,
                font_system,
                swash_cache,
                footer_buf,
                ix,
                iy,
                s,
                &[],
                emoji_pixmap_cache,
            );
        }
        PreparedSpecial::Voice {
            dur_buf,
            seed,
            card_h,
            ..
        } => {
            draw_subcard(pixmap, x, y, avail_w, *card_h);
            draw_voice_waveform(
                pixmap,
                x + 9.0 * s,
                y + 4.0 * s,
                avail_w - 18.0 * s,
                *card_h - 8.0 * s,
                s,
                accent,
                *seed,
            );
            draw_text_buffer(
                pixmap,
                font_system,
                swash_cache,
                dur_buf,
                x + 53.0 * s,
                y + *card_h - 20.0 * s,
                s,
                &[],
                emoji_pixmap_cache,
            );
        }
        PreparedSpecial::Audio {
            title_buf,
            sub_buf,
            card_h,
            ..
        } => {
            draw_subcard(pixmap, x, y, avail_w, *card_h);
            let badge_sz = 36.0 * s;
            draw_audio_badge(
                pixmap,
                x + 9.0 * s,
                y + (*card_h - badge_sz) * 0.5,
                badge_sz,
                accent,
            );
            draw_text_buffer(
                pixmap,
                font_system,
                swash_cache,
                title_buf,
                x + 53.0 * s,
                y + 9.0 * s,
                s,
                &[],
                emoji_pixmap_cache,
            );
            draw_text_buffer(
                pixmap,
                font_system,
                swash_cache,
                sub_buf,
                x + 53.0 * s,
                y + 28.0 * s,
                s,
                &[],
                emoji_pixmap_cache,
            );
        }
        PreparedSpecial::VideoNote {
            dur_buf,
            dur_w,
            diameter,
        } => {
            draw_video_note_circle(pixmap, x, y, *diameter, s, thumb, accent);
            let pill_w = dur_w + 12.0 * s;
            let pill_h = 18.0 * s;
            let px = x + (*diameter - pill_w) * 0.5;
            let py = y + *diameter - pill_h - 8.0 * s;
            if let Some(pp) = rounded_rect_path(
                px,
                py,
                pill_w,
                pill_h,
                pill_h * 0.5,
                pill_h * 0.5,
                pill_h * 0.5,
                pill_h * 0.5,
            ) {
                let mut fill = Paint::default();
                fill.set_color_rgba8(10, 10, 20, 175);
                fill.anti_alias = true;
                pixmap.fill_path(&pp, &fill, FillRule::Winding, Transform::identity(), None);
            }
            draw_text_buffer(
                pixmap,
                font_system,
                swash_cache,
                dur_buf,
                px + 6.0 * s,
                py + 1.5 * s,
                s,
                &[],
                emoji_pixmap_cache,
            );
        }
        PreparedSpecial::Contact {
            name_buf,
            phone_buf,
            contact_name,
            card_h,
            ..
        } => {
            draw_subcard(pixmap, x, y, avail_w, *card_h);
            let av_sz = 36.0 * s;
            let seed = contact_name.bytes().fold(31i64, |acc, b| {
                acc.wrapping_mul(37).wrapping_add(i64::from(b))
            });
            draw_avatar(
                pixmap,
                font_system,
                swash_cache,
                emoji_pixmap_cache,
                x + 9.0 * s,
                y + (*card_h - av_sz) * 0.5,
                av_sz,
                seed,
                contact_name,
                None,
            );
            draw_text_buffer(
                pixmap,
                font_system,
                swash_cache,
                name_buf,
                x + 53.0 * s,
                y + 9.0 * s,
                s,
                &[],
                emoji_pixmap_cache,
            );
            draw_text_buffer(
                pixmap,
                font_system,
                swash_cache,
                phone_buf,
                x + 53.0 * s,
                y + 28.0 * s,
                s,
                &[],
                emoji_pixmap_cache,
            );
        }
        PreparedSpecial::Location {
            title_buf,
            sub_buf,
            map_h,
            ..
        } => {
            draw_location_map(pixmap, x, y, avail_w, *map_h, s, accent);
            let ty = y + *map_h + 6.0 * s;
            draw_text_buffer(
                pixmap,
                font_system,
                swash_cache,
                title_buf,
                x,
                ty,
                s,
                &[],
                emoji_pixmap_cache,
            );
            if let Some(sb) = sub_buf {
                draw_text_buffer(
                    pixmap,
                    font_system,
                    swash_cache,
                    sb,
                    x,
                    ty + 18.0 * s,
                    s,
                    &[],
                    emoji_pixmap_cache,
                );
            }
        }
        PreparedSpecial::Document {
            ext_buf,
            ext_w,
            name_buf,
            size_buf,
            card_h,
            ..
        } => {
            draw_subcard(pixmap, x, y, avail_w, *card_h);
            let dw = 36.0 * s;
            let dh = 40.0 * s;
            let dx = x + 9.0 * s;
            let dy = y + (*card_h - dh) * 0.5;
            draw_document_badge(pixmap, dx, dy, dw, dh, s, accent);
            draw_text_buffer(
                pixmap,
                font_system,
                swash_cache,
                ext_buf,
                dx + (dw - ext_w) * 0.5,
                dy + (dh - 14.0 * s) * 0.5 + 2.0 * s,
                s,
                &[],
                emoji_pixmap_cache,
            );
            draw_text_buffer(
                pixmap,
                font_system,
                swash_cache,
                name_buf,
                x + 54.0 * s,
                y + 10.0 * s,
                s,
                &[],
                emoji_pixmap_cache,
            );
            draw_text_buffer(
                pixmap,
                font_system,
                swash_cache,
                size_buf,
                x + 54.0 * s,
                y + 29.0 * s,
                s,
                &[],
                emoji_pixmap_cache,
            );
        }
        PreparedSpecial::Banner {
            tag_buf,
            title_buf,
            sub_buf,
            card_h,
            ..
        } => {
            draw_subcard(pixmap, x, y, avail_w, *card_h);
            if let Some(bar) = rounded_rect_path(x, y, 3.5 * s, *card_h, 2.0 * s, 0.0, 0.0, 2.0 * s)
            {
                let mut bp = Paint::default();
                bp.set_color_rgba8(accent.0, accent.1, accent.2, 235);
                bp.anti_alias = true;
                pixmap.fill_path(&bar, &bp, FillRule::Winding, Transform::identity(), None);
            }
            let ix = x + 11.0 * s;
            draw_text_buffer(
                pixmap,
                font_system,
                swash_cache,
                tag_buf,
                ix,
                y + 8.0 * s,
                s,
                &[],
                emoji_pixmap_cache,
            );
            draw_text_buffer(
                pixmap,
                font_system,
                swash_cache,
                title_buf,
                ix,
                y + 25.0 * s,
                s,
                &[],
                emoji_pixmap_cache,
            );
            draw_text_buffer(
                pixmap,
                font_system,
                swash_cache,
                sub_buf,
                ix,
                y + 44.0 * s,
                s,
                &[],
                emoji_pixmap_cache,
            );
        }
        PreparedSpecial::Service { .. } => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn make_plain_buffer(
    font_system: &mut FontSystem,
    text: &str,
    font_size: f32,
    line_h: f32,
    max_w: f32,
    weight: Weight,
    color: CtColor,
    wrap: bool,
) -> Buffer {
    let mut b = Buffer::new(font_system, Metrics::new(font_size, line_h));
    b.set_wrap(if wrap { Wrap::WordOrGlyph } else { Wrap::None });
    b.set_size(Some(max_w), if wrap { None } else { Some(line_h * 1.2) });
    let attrs = Attrs::new()
        .family(Family::Name("Noto Sans"))
        .weight(weight)
        .color(color);
    b.set_text(text, &attrs, Shaping::Advanced, None);
    b.shape_until_scroll(font_system, false);
    b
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
