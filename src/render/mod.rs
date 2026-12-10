pub mod assets;
pub mod cards;
pub mod encode;
pub mod painter;
pub mod smart_crop;

use std::collections::HashMap;
use std::sync::Arc;

use image::RgbaImage;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tracing::{Instrument, Span, field, info_span};

use crate::error::{AppError, AppResult};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuoteOutputFormat {
    WebpSticker {
        exact_512_edge: bool,
    },
    /// Transparent PNG document (`/q p` / `/q png`)
    PngImage,
    /// Decorated backdrop image sent as photo (`/q i` / `/q img`)
    BackdropPhoto {
        backdrop: QuoteBackdrop,
    },
    /// Vertical 9:16 story image (`1080x1920`) on decorative backdrop (`/q s` / `/q stories`)
    StoryPhoto {
        backdrop: QuoteBackdrop,
    },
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

#[derive(Debug, Clone)]
pub struct QuoteReplyPreview {
    pub author_id: i64,
    pub author_name: String,
    pub snippet: String,
}

#[derive(Debug, Clone)]
pub struct QuotedFragment {
    pub text: String,
    pub entities: Vec<QuoteEntity>,
}

#[derive(Debug, Clone)]
pub struct QuoteBubbleInput {
    pub sender_id: i64,
    pub sender_name: String,
    pub role_badge: Option<String>,
    pub topic_name: Option<String>,
    pub avatar_rgba: Option<Arc<RgbaImage>>,
    pub text: String,
    pub entities: Vec<QuoteEntity>,
    pub quoted_fragment: Option<QuotedFragment>,
    pub reply: Option<QuoteReplyPreview>,
    pub media_rgba: Option<Arc<RgbaImage>>,
    pub album_media: Vec<Arc<RgbaImage>>,
    pub special: Option<QuoteSpecialCard>,
    pub custom_emojis: HashMap<String, Arc<RgbaImage>>,
}

#[derive(Debug, Clone)]
pub struct QuoteRenderJob {
    pub messages: Vec<QuoteBubbleInput>,
    pub scale: f32,
    pub style: QuoteBubbleStyle,
    pub output_format: QuoteOutputFormat,
    pub show_role_badge: bool,
    pub show_topic_badge: bool,
    pub smart_crop: bool,
    pub twemoji_map: HashMap<String, Arc<RgbaImage>>,
}

#[derive(Debug, Clone)]
pub struct RenderedQuote {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub format: QuoteOutputFormat,
}

#[derive(Clone)]
pub struct QuoteRenderer {
    semaphore: Arc<Semaphore>,
    admission: Arc<Semaphore>,
}

impl QuoteRenderer {
    pub fn new(max_workers: usize) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(max_workers.max(1))),
            admission: Arc::new(Semaphore::new(2)),
        }
    }

    pub(crate) fn try_admit(
        &self,
    ) -> Result<tokio::sync::SemaphorePermit<'_>, tokio::sync::TryAcquireError> {
        self.admission.try_acquire()
    }

    pub(crate) async fn admit(
        &self,
    ) -> Result<tokio::sync::SemaphorePermit<'_>, tokio::sync::AcquireError> {
        self.admission.acquire().await
    }

    pub async fn render(&self, job: QuoteRenderJob) -> AppResult<RenderedQuote> {
        let format = match job.output_format {
            QuoteOutputFormat::WebpSticker { .. } => "webp",
            QuoteOutputFormat::PngImage => "png",
            QuoteOutputFormat::BackdropPhoto { .. } => "img",
            QuoteOutputFormat::StoryPhoto { .. } => "stories",
        };
        let span = info_span!(
            "quote.render",
            otel.kind = "internal",
            quotly.bubbles = job.messages.len(),
            quotly.output_format = format,
            quotly.style = job.style.as_db(),
            quotly.smart_crop = job.smart_crop,
            error.kind = field::Empty,
        );
        async {
            let result = self.render_in_worker(job).await;
            if let Err(err) = &result {
                record_span_error(err);
            }
            result
        }
        .instrument(span)
        .await
    }

    async fn render_in_worker(&self, job: QuoteRenderJob) -> AppResult<RenderedQuote> {
        let _permit = self
            .semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|err| AppError::Render(format!("render semaphore closed: {err}")))?;

        let span = Span::current();
        tokio::task::spawn_blocking(move || span.in_scope(|| render_sync(&job)))
            .await
            .map_err(|err| AppError::Render(format!("render worker panicked: {err}")))?
    }
}

pub fn render_sync(job: &QuoteRenderJob) -> AppResult<RenderedQuote> {
    if job.messages.is_empty() {
        return Err(AppError::Render(
            "cannot render quote with 0 messages".to_owned(),
        ));
    }
    let rgba = painter::paint_quote(job)?;
    match job.output_format {
        QuoteOutputFormat::PngImage
        | QuoteOutputFormat::BackdropPhoto { .. }
        | QuoteOutputFormat::StoryPhoto { .. } => {
            let (w, h) = (rgba.width(), rgba.height());
            let bytes = encode::encode_png(&rgba)?;
            Ok(RenderedQuote {
                bytes,
                width: w,
                height: h,
                format: job.output_format,
            })
        }
        QuoteOutputFormat::WebpSticker { exact_512_edge } => {
            let has_photo = job
                .messages
                .iter()
                .any(|m| m.media_rgba.is_some() || !m.album_media.is_empty());
            let (bytes, w, h) = encode::encode_webp_sticker(&rgba, exact_512_edge, has_photo)?;
            Ok(RenderedQuote {
                bytes,
                width: w,
                height: h,
                format: QuoteOutputFormat::WebpSticker { exact_512_edge },
            })
        }
    }
}
