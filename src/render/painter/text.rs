use std::collections::HashMap;
use std::sync::Arc;

use cosmic_text::{
    Attrs, Buffer, Color as CtColor, Family, FontSystem, Metrics, Shaping, Style, SwashCache,
    SwashContent, Weight, Wrap,
};
use fast_image_resize::{FilterType as FirFilterType, ResizeAlg};
use image::RgbaImage;
use tiny_skia::{FillRule, Paint, Pixmap, PixmapPaint, Transform};
use unicode_segmentation::UnicodeSegmentation;

use crate::features::text::is_emoji_grapheme;
use crate::render::cards::rounded_rect_path;
use crate::render::encode::{div_255, resize_rgba, straight_rgba_to_pixmap};
use crate::render::{QuoteEntity, QuoteEntityKind};

use super::chrome::fill_rect_rgba;

// Style bit flags packed into cosmic-text Attrs::metadata lower 12 bits
pub(super) const STYLE_BOLD: usize = 1 << 0;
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

#[allow(clippy::too_many_arguments)]
pub(super) fn make_plain_buffer(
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

/// 3-pass text renderer over `cosmic_text::Buffer::layout_runs()`:
/// 1. Underlays (`CODE` pills, `PRE` blocks, `QUOTE` left border)
/// 2. Glyphs (`SwashContent::Mask` / `Color`) + inline Twemoji/CustomEmoji PNGs + underline/strikethrough
/// 3. Overlays (`SPOILER` translucent stippled mask)
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_text_buffer(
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

pub(super) fn attrs_from_style(
    style: usize,
    color: CtColor,
    inline_asset_idx: usize,
) -> Attrs<'static> {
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

pub(super) fn build_rich_spans(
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

pub(super) fn build_plain_emoji_spans(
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

pub(super) fn measure_buffer_width(buf: &Buffer) -> f32 {
    buf.layout_runs().map(|r| r.line_w).fold(0.0f32, f32::max)
}

pub(super) fn truncate_single_line(s: &str, max_chars: usize) -> String {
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
