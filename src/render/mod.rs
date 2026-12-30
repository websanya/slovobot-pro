#[cfg(feature = "renderer")]
pub mod assets;
#[cfg(feature = "renderer")]
pub mod cards;
#[cfg(feature = "renderer")]
pub mod encode;
#[cfg(feature = "renderer")]
pub mod painter;
#[cfg(feature = "renderer")]
pub mod smart_crop;

#[cfg(feature = "renderer")]
use std::collections::HashMap;
#[cfg(feature = "renderer")]
use std::sync::Arc;

#[cfg(feature = "renderer")]
use image::RgbaImage;
use serde::{Deserialize, Serialize};
#[cfg(feature = "renderer")]
use tokio::sync::Semaphore;
#[cfg(feature = "renderer")]
use tracing::{Instrument, Span, field, info_span};

#[cfg(feature = "renderer")]
use crate::error::{AppError, AppResult};
#[cfg(feature = "renderer")]
use crate::features::daily_games::DailyGameKind;
#[cfg(feature = "renderer")]
use crate::observability::record_span_error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QuoteBubbleStyle {
    #[default]
    Glass,
    Classic,
}

impl QuoteBubbleStyle {
    pub fn from_db(s: &str) -> Self {
        if s.eq_ignore_ascii_case("classic") {
            Self::Classic
        } else {
            Self::Glass
        }
    }

    pub fn as_db(self) -> &'static str {
        match self {
            Self::Glass => "glass",
            Self::Classic => "classic",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QuoteBackdrop {
    #[default]
    Aurora,
    Mesh,
    Doodle,
}

impl QuoteBackdrop {
    pub fn from_db(s: &str) -> Self {
        if s.eq_ignore_ascii_case("mesh") {
            Self::Mesh
        } else if s.eq_ignore_ascii_case("doodle") {
            Self::Doodle
        } else {
            Self::Aurora
        }
    }

    pub fn as_db(self) -> &'static str {
        match self {
            Self::Aurora => "aurora",
            Self::Mesh => "mesh",
            Self::Doodle => "doodle",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PartialQuoteMode {
    #[default]
    Framed,
    Plain,
    Off,
}

impl PartialQuoteMode {
    pub fn from_db(s: &str) -> Self {
        if s.eq_ignore_ascii_case("plain") {
            Self::Plain
        } else if s.eq_ignore_ascii_case("off") {
            Self::Off
        } else {
            Self::Framed
        }
    }

    pub fn as_db(self) -> &'static str {
        match self {
            Self::Framed => "framed",
            Self::Plain => "plain",
            Self::Off => "off",
        }
    }
}

#[cfg(feature = "renderer")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuoteOutputFormat {
    WebpSticker {
        exact_512_edge: bool,
    },
    /// Decorated backdrop image sent as photo (`/q i` / `/q img`)
    BackdropPhoto {
        backdrop: QuoteBackdrop,
    },
}

#[cfg(feature = "renderer")]
pub const MIN_READABLE_BODY_PX_AT_208: f32 = 9.8;

#[cfg(feature = "renderer")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QuoteLayoutPreset {
    Baseline,
    #[default]
    Compact,
    Wide,
}

#[cfg(feature = "renderer")]
impl QuoteLayoutPreset {
    pub fn as_label(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::Compact => "compact",
            Self::Wide => "wide",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", content = "value")]
pub enum QuoteEntityKind {
    Bold,
    Italic,
    Underline,
    Strikethrough,
    Code,
    Pre,
    Link,
    Spoiler,
    Blockquote,
    CustomEmoji(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuoteEntity {
    pub offset_utf16: usize,
    pub length_utf16: usize,
    pub kind: QuoteEntityKind,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PollOptionCard {
    pub text: String,
    pub voter_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum QuoteSpecialCard {
    Poll {
        question: String,
        is_quiz: bool,
        is_closed: bool,
        total_voters: u32,
        options: Vec<PollOptionCard>,
    },
    Voice {
        duration_secs: u32,
        seed: u64,
    },
    Audio {
        title: String,
        performer: Option<String>,
        duration_secs: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thumbnail_file_id: Option<String>,
    },
    VideoNote {
        duration_secs: u32,
    },
    Contact {
        name: String,
        phone: String,
    },
    Location {
        latitude: f64,
        longitude: f64,
        title: Option<String>,
        address: Option<String>,
    },
    Document {
        file_name: String,
        size_bytes: u32,
        mime: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thumbnail_file_id: Option<String>,
    },
    Giveaway {
        title: String,
        subtitle: String,
    },
    Story {
        chat_title: String,
    },
    Service {
        text: String,
    },
}

#[cfg(feature = "renderer")]
#[derive(Debug, Clone)]
pub struct QuoteReplyPreview {
    pub author_id: i64,
    pub author_name: String,
    pub snippet: String,
}

#[cfg(feature = "renderer")]
#[derive(Debug, Clone)]
pub struct QuotedFragment {
    pub text: String,
    pub entities: Vec<QuoteEntity>,
}

#[cfg(feature = "renderer")]
#[derive(Debug, Clone)]
pub struct QuoteStatusEmoji {
    pub image: Arc<RgbaImage>,
    pub needs_repainting: bool,
}

#[cfg(feature = "renderer")]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum QuoteMediaKind {
    #[default]
    Photo,
    Sticker,
    Gif,
}

#[cfg(feature = "renderer")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuoteBadgeRole {
    Owner,
    Admin,
    Member,
}

#[cfg(feature = "renderer")]
impl QuoteBadgeRole {
    pub fn as_db(&self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Admin => "admin",
            Self::Member => "member",
        }
    }

    pub fn from_db(s: &str) -> Option<Self> {
        match s {
            "owner" => Some(Self::Owner),
            "admin" => Some(Self::Admin),
            "member" => Some(Self::Member),
            _ => None,
        }
    }
}

#[cfg(feature = "renderer")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuoteRoleBadge {
    pub text: String,
    pub role: QuoteBadgeRole,
    pub text_rgba: [u8; 4],
    pub bg_rgba: [u8; 4],
}

#[cfg(feature = "renderer")]
impl QuoteRoleBadge {
    pub fn owner(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            role: QuoteBadgeRole::Owner,
            text_rgba: [0xD0, 0xB6, 0xFF, 0xF5],
            bg_rgba: [0x9B, 0x6C, 0xFF, 0x2C],
        }
    }

    pub fn admin(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            role: QuoteBadgeRole::Admin,
            text_rgba: [0x86, 0xEB, 0xAD, 0xF5],
            bg_rgba: [0x44, 0xC4, 0x7C, 0x2A],
        }
    }

    pub fn member(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            role: QuoteBadgeRole::Member,
            text_rgba: [0xBE, 0xC4, 0xD0, 0xE8],
            bg_rgba: [0xFF, 0xFF, 0xFF, 0x1A],
        }
    }
}

#[cfg(feature = "renderer")]
#[derive(Debug, Clone)]
pub struct QuoteBubbleInput {
    pub sender_id: i64,
    pub sender_name: String,
    pub role_badge: Option<QuoteRoleBadge>,
    pub topic_name: Option<String>,
    pub avatar_rgba: Option<Arc<RgbaImage>>,
    pub emoji_status: Option<QuoteStatusEmoji>,
    pub text: String,
    pub entities: Vec<QuoteEntity>,
    pub quoted_fragment: Option<QuotedFragment>,
    pub reply: Option<QuoteReplyPreview>,
    pub media_rgba: Option<Arc<RgbaImage>>,
    pub media_kind: QuoteMediaKind,
    pub album_media: Vec<Arc<RgbaImage>>,
    pub special: Option<QuoteSpecialCard>,
    pub custom_emojis: HashMap<String, Arc<RgbaImage>>,
}

#[cfg(feature = "renderer")]
#[derive(Debug, Clone)]
pub struct StatCardInput {
    pub user_id: i64,
    pub display_name: String,
    pub subtitle: String,
    pub avatar_rgba: Option<Arc<RgbaImage>>,
    pub metrics: Vec<(String, String)>,
    pub pills_caption: Option<String>,
    pub top_words: Vec<String>,
}

#[cfg(feature = "renderer")]
#[derive(Debug, Clone)]
pub struct DailyBadgeInput {
    pub game_kind: DailyGameKind,
    pub winner_user_id: i64,
    pub winner_name: String,
    pub avatar_rgba: Option<Arc<RgbaImage>>,
    pub date_label: String,
    pub total_wins: i64,
    pub streak_len: i32,
    pub is_combo: bool,
    pub twemoji_map: HashMap<String, Arc<RgbaImage>>,
}

#[cfg(feature = "renderer")]
#[derive(Debug, Clone)]
pub struct QuoteRenderJob {
    pub messages: Vec<QuoteBubbleInput>,
    pub scale: f32,
    pub style: QuoteBubbleStyle,
    pub output_format: QuoteOutputFormat,
    pub show_role_badge: bool,
    pub show_topic_badge: bool,
    pub smart_crop: bool,
    pub show_avatar: bool,
    pub layout_preset: QuoteLayoutPreset,
    pub twemoji_map: HashMap<String, Arc<RgbaImage>>,
}

#[cfg(feature = "renderer")]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[cfg(feature = "renderer")]
#[derive(Debug, Clone, PartialEq)]
pub struct QuoteBubbleInspection {
    pub is_service: bool,
    pub bubble_rect: LayoutRect,
    pub avatar_rect: Option<LayoutRect>,
    pub header_rect: Option<LayoutRect>,
    pub header_line_rects: Vec<LayoutRect>,
    pub badge_rect: Option<LayoutRect>,
    pub topic_rect: Option<LayoutRect>,
    pub reply_rect: Option<LayoutRect>,
    pub media_rect: Option<LayoutRect>,
    pub partial_quote_rect: Option<LayoutRect>,
    pub body_rect: Option<LayoutRect>,
    pub body_lines: usize,
    pub min_contrast_on_light: f32,
    pub min_contrast_on_dark: f32,
}

#[cfg(feature = "renderer")]
#[derive(Debug, Clone, PartialEq)]
pub struct QuoteLayoutInspection {
    pub preset: QuoteLayoutPreset,
    pub show_avatar: bool,
    pub canvas_w: u32,
    pub canvas_h: u32,
    pub sticker_w: u32,
    pub sticker_h: u32,
    pub encoded_bytes_len: usize,
    pub is_lossless_webp: bool,
    pub raster_scale: f32,
    pub rendered_body_font_px: f32,
    pub effective_body_px_160: f32,
    pub effective_body_px_208: f32,
    pub effective_body_px_240: f32,
    pub total_body_lines: usize,
    pub fits_readability_budget: bool,
    pub bubbles: Vec<QuoteBubbleInspection>,
}

#[cfg(feature = "renderer")]
#[derive(Debug, Clone)]
pub struct RenderedQuote {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub format: QuoteOutputFormat,
}

#[cfg(feature = "renderer")]
#[derive(Clone)]
pub struct QuoteRenderer {
    semaphore: Arc<Semaphore>,
    #[cfg_attr(not(feature = "quotes"), allow(dead_code))]
    admission: Arc<Semaphore>,
}

#[cfg(feature = "renderer")]
impl QuoteRenderer {
    pub fn new(max_workers: usize) -> Self {
        let workers = max_workers.max(1);
        Self {
            semaphore: Arc::new(Semaphore::new(workers)),
            admission: Arc::new(Semaphore::new(workers.max(2))),
        }
    }

    #[cfg_attr(not(feature = "quotes"), allow(dead_code))]
    pub(crate) fn try_admit(
        &self,
    ) -> Result<tokio::sync::SemaphorePermit<'_>, tokio::sync::TryAcquireError> {
        self.admission.try_acquire()
    }

    #[cfg_attr(not(feature = "quotes"), allow(dead_code))]
    pub(crate) async fn admit(
        &self,
    ) -> Result<tokio::sync::SemaphorePermit<'_>, tokio::sync::AcquireError> {
        self.admission.acquire().await
    }

    pub async fn render(&self, job: QuoteRenderJob) -> AppResult<RenderedQuote> {
        self.render_inspected(job).await.map(|(r, _)| r)
    }

    pub async fn render_inspected(
        &self,
        job: QuoteRenderJob,
    ) -> AppResult<(RenderedQuote, QuoteLayoutInspection)> {
        let format = match job.output_format {
            QuoteOutputFormat::WebpSticker { .. } => "webp",
            QuoteOutputFormat::BackdropPhoto { .. } => "img",
        };
        let span = info_span!(
            "quote.render",
            otel.kind = "internal",
            quotly.bubbles = job.messages.len(),
            quotly.output_format = format,
            quotly.style = job.style.as_db(),
            quotly.smart_crop = job.smart_crop,
            quotly.preset = field::Empty,
            quotly.show_avatar = job.show_avatar,
            quotly.fits_budget = field::Empty,
            error.kind = field::Empty,
        );
        async {
            let result = self.render_inspected_in_worker(job).await;
            match &result {
                Ok((_, insp)) => {
                    Span::current().record("quotly.preset", insp.preset.as_label());
                    Span::current().record("quotly.fits_budget", insp.fits_readability_budget);
                }
                Err(err) => record_span_error(err),
            }
            result
        }
        .instrument(span)
        .await
    }

    async fn render_inspected_in_worker(
        &self,
        job: QuoteRenderJob,
    ) -> AppResult<(RenderedQuote, QuoteLayoutInspection)> {
        let permit = self
            .semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|err| AppError::Render(format!("render semaphore closed: {err}")))?;

        let span = Span::current();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            span.in_scope(|| render_with_inspection(&job))
        })
        .await
        .map_err(|err| AppError::Render(format!("render worker panicked: {err}")))?
    }

    /// Render a 512x512 WebP badge sticker for a daily game winner inside the same bounded
    /// render worker semaphore as `/q`.
    pub async fn render_daily_badge(&self, input: DailyBadgeInput) -> AppResult<Vec<u8>> {
        let permit = self
            .semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|err| AppError::Render(format!("render semaphore closed: {err}")))?;
        let span = info_span!(
            "daily_badge.render",
            otel.kind = "internal",
            daily_game.kind = input.game_kind.as_db(),
            error.kind = field::Empty,
        );
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            span.in_scope(|| render_daily_badge_sync(&input))
        })
        .await
        .map_err(|err| AppError::Render(format!("badge render worker panicked: {err}")))?
    }

    /// Render a compact dark-glass PNG stat card for `/me` inside the same bounded
    /// render worker semaphore as `/q`.
    #[cfg_attr(not(feature = "stats"), allow(dead_code))]
    pub async fn render_stat_card(&self, input: StatCardInput) -> AppResult<Vec<u8>> {
        let permit = self
            .semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|err| AppError::Render(format!("render semaphore closed: {err}")))?;
        let span = info_span!(
            "stat_card.render",
            otel.kind = "internal",
            error.kind = field::Empty,
        );
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            span.in_scope(|| render_stat_card_sync(&input))
        })
        .await
        .map_err(|err| AppError::Render(format!("stat card render worker panicked: {err}")))?
    }

    /// Render a compact dark-glass JPEG stat card (for Telegram `InlineQueryResultPhoto`)
    /// inside the same bounded render worker semaphore as `/q`. Returns `(jpeg_bytes, width, height)`.
    #[cfg_attr(not(any(feature = "stats", feature = "miniapp")), allow(dead_code))]
    pub async fn render_stat_card_jpeg(
        &self,
        input: StatCardInput,
    ) -> AppResult<(Vec<u8>, u32, u32)> {
        let permit = self
            .semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|err| AppError::Render(format!("render semaphore closed: {err}")))?;
        let span = info_span!(
            "stat_card_jpeg.render",
            otel.kind = "internal",
            error.kind = field::Empty,
        );
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            span.in_scope(|| render_stat_card_jpeg_sync(&input))
        })
        .await
        .map_err(|err| AppError::Render(format!("stat card render worker panicked: {err}")))?
    }
}

#[cfg(feature = "renderer")]
pub fn render_stat_card_sync(input: &StatCardInput) -> AppResult<Vec<u8>> {
    let rgba = painter::paint_stat_card(input)?;
    encode::encode_png(&rgba)
}

#[cfg(feature = "renderer")]
pub fn render_stat_card_jpeg_sync(input: &StatCardInput) -> AppResult<(Vec<u8>, u32, u32)> {
    let rgba = painter::paint_stat_card(input)?;
    let (w, h) = (rgba.width(), rgba.height());
    let bytes = encode::encode_jpeg(&rgba, 90)?;
    Ok((bytes, w, h))
}

#[cfg(feature = "renderer")]
pub fn render_daily_badge_sync(input: &DailyBadgeInput) -> AppResult<Vec<u8>> {
    let rgba = painter::paint_daily_badge(input)?;
    let (bytes, _, _) = encode::encode_webp_sticker(&rgba, true, input.avatar_rgba.is_some())?;
    Ok(bytes)
}

#[cfg(feature = "renderer")]
fn snap_canvas_edge_to_512(rgba: RgbaImage) -> RgbaImage {
    let (w, h) = (rgba.width(), rgba.height());
    let max_side = w.max(h);
    if max_side == 511 {
        let (nw, nh) = if w == 511 { (w + 1, h) } else { (w, h + 1) };
        let mut padded = RgbaImage::new(nw, nh);
        image::imageops::overlay(&mut padded, &rgba, 0, 0);
        padded
    } else if max_side == 513 {
        let last_col_clear = w == 513 && (0..h).all(|y| rgba.get_pixel(w - 1, y).0[3] == 0);
        let last_row_clear = h == 513 && (0..w).all(|x| rgba.get_pixel(x, h - 1).0[3] == 0);
        let first_col_clear = w == 513 && (0..h).all(|y| rgba.get_pixel(0, y).0[3] == 0);
        let first_row_clear = h == 513 && (0..w).all(|x| rgba.get_pixel(x, 0).0[3] == 0);
        if last_col_clear {
            image::imageops::crop_imm(&rgba, 0, 0, 512, h).to_image()
        } else if last_row_clear {
            image::imageops::crop_imm(&rgba, 0, 0, w, 512).to_image()
        } else if first_col_clear {
            image::imageops::crop_imm(&rgba, 1, 0, 512, h).to_image()
        } else if first_row_clear {
            image::imageops::crop_imm(&rgba, 0, 1, w, 512).to_image()
        } else {
            rgba
        }
    } else {
        rgba
    }
}

#[cfg(feature = "renderer")]
pub fn render_with_inspection(
    job: &QuoteRenderJob,
) -> AppResult<(RenderedQuote, QuoteLayoutInspection)> {
    if job.messages.is_empty() {
        return Err(AppError::Render(
            "cannot render quote with 0 messages".to_owned(),
        ));
    }
    let (rgba, mut inspection) = painter::paint_quote_with_inspection(job)?;
    let has_readable_text = inspection.total_body_lines > 0
        || job
            .messages
            .iter()
            .any(|m| m.quoted_fragment.is_some() || m.special.is_some());
    let rendered = match job.output_format {
        QuoteOutputFormat::BackdropPhoto { .. } => {
            let (w, h) = (rgba.width(), rgba.height());
            let bytes = encode::encode_png(&rgba)?;
            inspection.sticker_w = w;
            inspection.sticker_h = h;
            inspection.encoded_bytes_len = bytes.len();
            inspection.is_lossless_webp = false;
            let max_side = w.max(h).max(1) as f32;
            inspection.effective_body_px_160 = 160.0 * inspection.rendered_body_font_px / max_side;
            inspection.effective_body_px_208 = 208.0 * inspection.rendered_body_font_px / max_side;
            inspection.effective_body_px_240 = 240.0 * inspection.rendered_body_font_px / max_side;
            // Фото `/q i` приходит в чат как picture, а не как стикер 512px, поэтому
            // порог читаемости 208px к нему не применяется: бюджет задается только
            // границами холста, так OTel-поле quotly.fits_budget честно отражает
            // лимит 8192x8192 для формата фото.
            inspection.fits_readability_budget =
                inspection.canvas_w <= 8192 && inspection.canvas_h <= 8192;
            RenderedQuote {
                bytes,
                width: w,
                height: h,
                format: job.output_format,
            }
        }
        QuoteOutputFormat::WebpSticker { exact_512_edge } => {
            let rgba = if exact_512_edge {
                snap_canvas_edge_to_512(rgba)
            } else {
                rgba
            };
            let has_photo = job
                .messages
                .iter()
                .any(|m| m.media_rgba.is_some() || !m.album_media.is_empty());
            let canvas_max = rgba.width().max(rgba.height()).max(1) as f32;
            let fitted_max = if canvas_max > 512.0 || (exact_512_edge && canvas_max != 512.0) {
                512.0
            } else {
                canvas_max
            };
            let (bytes, w, h) = encode::encode_webp_sticker(&rgba, exact_512_edge, has_photo)?;
            let rendered_body_px = inspection.rendered_body_font_px * (fitted_max / canvas_max);
            inspection.rendered_body_font_px = rendered_body_px;
            inspection.sticker_w = w;
            inspection.sticker_h = h;
            inspection.encoded_bytes_len = bytes.len();
            inspection.is_lossless_webp = encode::webp_is_lossless(&bytes);
            let sticker_max = w.max(h).max(1) as f32;
            inspection.effective_body_px_160 = 160.0 * rendered_body_px / sticker_max;
            inspection.effective_body_px_208 = 208.0 * rendered_body_px / sticker_max;
            inspection.effective_body_px_240 = 240.0 * rendered_body_px / sticker_max;
            inspection.fits_readability_budget = if has_readable_text {
                inspection.effective_body_px_208 >= MIN_READABLE_BODY_PX_AT_208
                    && inspection.canvas_w <= 8192
                    && inspection.canvas_h <= 8192
            } else {
                inspection.canvas_w <= 8192 && inspection.canvas_h <= 8192
            };
            RenderedQuote {
                bytes,
                width: w,
                height: h,
                format: QuoteOutputFormat::WebpSticker { exact_512_edge },
            }
        }
    };
    Ok((rendered, inspection))
}

#[cfg(feature = "renderer")]
pub fn render_sync(job: &QuoteRenderJob) -> AppResult<RenderedQuote> {
    render_with_inspection(job).map(|(rendered, _)| rendered)
}
