use std::collections::HashMap;
use std::sync::Arc;

use cosmic_text::{
    Attrs, Buffer, Color as CtColor, Family, FontSystem, Metrics, Shaping, SwashCache, Weight, Wrap,
};
use image::RgbaImage;
use tiny_skia::{FillRule, Paint, Pixmap, Stroke, Transform};

use crate::render::QuoteSpecialCard;
use crate::render::cards::{
    draw_audio_badge, draw_document_badge, draw_location_map, draw_video_note_circle,
    draw_voice_waveform, format_file_size, format_media_duration, rounded_rect_path,
};

use super::chrome::draw_avatar;
use super::text::{
    STYLE_BOLD, attrs_from_style, build_plain_emoji_spans, draw_text_buffer, make_plain_buffer,
    measure_buffer_width, truncate_single_line,
};

pub(super) struct PreparedPollOption {
    label_buf: Buffer,
    pct_buf: Buffer,
    pct_w: f32,
    fraction: f32,
    row_h: f32,
}

pub(super) enum PreparedSpecial {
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

#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_special_card(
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
            ..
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
            ..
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
pub(super) fn draw_special_card(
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
