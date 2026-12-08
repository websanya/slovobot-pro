pub mod assets;
pub mod encode;
pub mod painter;
pub mod smart_crop;

use std::collections::HashMap;
use std::sync::Arc;

use image::RgbaImage;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use crate::error::{AppError, AppResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuoteOutputFormat {
    WebpSticker { exact_512_edge: bool },
    PngImage,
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

#[derive(Debug, Clone)]
pub struct QuoteReplyPreview {
    pub author_id: i64,
    pub author_name: String,
    pub snippet: String,
}

#[derive(Debug, Clone)]
pub struct QuoteBubbleInput {
    pub sender_id: i64,
    pub sender_name: String,
    pub role_badge: Option<String>,
    pub avatar_rgba: Option<Arc<RgbaImage>>,
    pub text: String,
    pub entities: Vec<QuoteEntity>,
    pub reply: Option<QuoteReplyPreview>,
    pub media_rgba: Option<Arc<RgbaImage>>,
    pub custom_emojis: HashMap<String, Arc<RgbaImage>>,
}

#[derive(Debug, Clone)]
pub struct QuoteRenderJob {
    pub messages: Vec<QuoteBubbleInput>,
    pub scale: f32,
    pub output_format: QuoteOutputFormat,
    pub show_role_badge: bool,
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
}

impl QuoteRenderer {
    pub fn new(max_workers: usize) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(max_workers.max(1))),
        }
    }

    pub async fn render(&self, job: QuoteRenderJob) -> AppResult<RenderedQuote> {
        let _permit = self
            .semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|err| AppError::Render(format!("render semaphore closed: {err}")))?;

        tokio::task::spawn_blocking(move || render_sync(&job))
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
        QuoteOutputFormat::PngImage => {
            let (w, h) = (rgba.width(), rgba.height());
            let bytes = encode::encode_png(&rgba)?;
            Ok(RenderedQuote {
                bytes,
                width: w,
                height: h,
                format: QuoteOutputFormat::PngImage,
            })
        }
        QuoteOutputFormat::WebpSticker { exact_512_edge } => {
            let has_photo = job.messages.iter().any(|m| m.media_rgba.is_some());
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
