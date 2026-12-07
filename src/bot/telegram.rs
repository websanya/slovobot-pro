use chrono::{Duration, Utc};
use sqlx::PgPool;
use teloxide::net::Download;
use teloxide::payloads::{SendDocumentSetters, SendMessageSetters, SendStickerSetters};
use teloxide::prelude::*;
use teloxide::types::{
    ChatKind, ChatMemberKind, InputFile, LinkPreviewOptions, MessageEntityKind, ParseMode,
    ReplyParameters, ThreadId,
};
use tracing::debug;

use crate::db::archive;
use crate::error::AppResult;
use crate::render::{QuoteEntity, QuoteEntityKind};

/// Send an HTML text message preserving Telegram Forum `message_thread_id`,
/// with automatic retry without thread_id if Telegram rejects General topic thread_id == 1.
pub async fn send_html(
    bot: &Bot,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<teloxide::types::MessageId>,
    html: &str,
) -> AppResult<Message> {
    let no_preview = LinkPreviewOptions {
        is_disabled: true,
        url: None,
        prefer_small_media: false,
        prefer_large_media: false,
        show_above_text: false,
    };

    let build = |tid: Option<ThreadId>| {
        let mut req = bot
            .send_message(chat_id, html)
            .parse_mode(ParseMode::Html)
            .link_preview_options(no_preview.clone());
        if let Some(t) = tid {
            req = req.message_thread_id(t);
        }
        if let Some(r) = reply_to {
            req = req.reply_parameters(ReplyParameters::new(r).allow_sending_without_reply());
        }
        req
    };

    match build(thread_id).await {
        Ok(m) => Ok(m),
        Err(err) if thread_id.is_some() && is_thread_not_found(&err) => {
            debug!(error = %err, "retrying send_message without message_thread_id");
            Ok(build(None).await?)
        }
        Err(err) => Err(err.into()),
    }
}

pub async fn send_webp_sticker(
    bot: &Bot,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<teloxide::types::MessageId>,
    bytes: Vec<u8>,
) -> AppResult<Message> {
    let build = |tid: Option<ThreadId>, data: Vec<u8>| {
        let mut req = bot.send_sticker(chat_id, InputFile::memory(data).file_name("quote.webp"));
        if let Some(t) = tid {
            req = req.message_thread_id(t);
        }
        if let Some(r) = reply_to {
            req = req.reply_parameters(ReplyParameters::new(r).allow_sending_without_reply());
        }
        req
    };

    match build(thread_id, bytes.clone()).await {
        Ok(m) => Ok(m),
        Err(err) if thread_id.is_some() && is_thread_not_found(&err) => {
            Ok(build(None, bytes).await?)
        }
        Err(err) => Err(err.into()),
    }
}

pub async fn send_png_document(
    bot: &Bot,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<teloxide::types::MessageId>,
    bytes: Vec<u8>,
) -> AppResult<Message> {
    let build = |tid: Option<ThreadId>, data: Vec<u8>| {
        let mut req = bot.send_document(chat_id, InputFile::memory(data).file_name("quote.png"));
        if let Some(t) = tid {
            req = req.message_thread_id(t);
        }
        if let Some(r) = reply_to {
            req = req.reply_parameters(ReplyParameters::new(r).allow_sending_without_reply());
        }
        req
    };

    match build(thread_id, bytes.clone()).await {
        Ok(m) => Ok(m),
        Err(err) if thread_id.is_some() && is_thread_not_found(&err) => {
            Ok(build(None, bytes).await?)
        }
        Err(err) => Err(err.into()),
    }
}

pub fn is_thread_not_found(err: &teloxide::RequestError) -> bool {
    let msg = err.to_string().to_lowercase();
    msg.contains("message thread not found") || msg.contains("topic_closed")
}

pub fn chat_type_str(chat: &teloxide::types::Chat) -> &'static str {
    match &chat.kind {
        ChatKind::Private(_) => "private",
        ChatKind::Public(pub_chat) => match pub_chat.kind {
            teloxide::types::PublicChatKind::Group => "group",
            teloxide::types::PublicChatKind::Supergroup(_) => "supergroup",
            teloxide::types::PublicChatKind::Channel(_) => "channel",
        },
    }
}

pub fn is_group_chat(chat: &teloxide::types::Chat) -> bool {
    !chat.is_private()
}

pub fn is_forum_chat(chat: &teloxide::types::Chat) -> bool {
    match &chat.kind {
        ChatKind::Public(pub_chat) => match &pub_chat.kind {
            teloxide::types::PublicChatKind::Supergroup(sg) => sg.is_forum,
            _ => false,
        },
        ChatKind::Private(_) => false,
    }
}

/// Telegram's synthetic user ID used when an anonymous group administrator posts as the group.
const GROUP_ANONYMOUS_BOT_ID: u64 = 1_087_968_824;

/// Maximum media file size downloaded from Telegram Bot API (10 MiB).
const MAX_TELEGRAM_DOWNLOAD_BYTES: usize = 10 * 1024 * 1024;

/// Check if user is an administrator or owner in a group chat (always true in private DM).
pub async fn is_chat_admin(bot: &Bot, chat_id: ChatId, user_id: UserId) -> bool {
    if chat_id.0 > 0 {
        return true;
    }
    match bot.get_chat_member(chat_id, user_id).await {
        Ok(member) => matches!(
            member.kind,
            ChatMemberKind::Owner(_) | ChatMemberKind::Administrator(_)
        ),
        Err(_) => false,
    }
}

/// Fail-closed administrator authorization check for a Telegram `Message`.
/// Rejects messages where `msg.from` is `None` (e.g., linked channel posts),
/// permits genuine anonymous admins posting as this exact group, and verifies
/// membership via `getChatMember` for regular users.
pub async fn is_message_from_chat_admin(bot: &Bot, msg: &Message) -> bool {
    let chat_id = msg.chat.id;
    if chat_id.0 > 0 {
        return true;
    }
    let Some(user) = msg.from.as_ref() else {
        return false;
    };
    if user.id.0 == GROUP_ANONYMOUS_BOT_ID
        && msg.sender_chat.as_ref().map(|c| c.id) == Some(chat_id)
    {
        return true;
    }
    is_chat_admin(bot, chat_id, user.id).await
}

/// Resolve and cache Telegram admin custom_title / role badge ("владелец" / "админ") for QuotLy bubbles.
pub async fn resolve_role_badge(
    bot: &Bot,
    pool: &PgPool,
    chat_id: i64,
    user_id: i64,
) -> Option<String> {
    if chat_id > 0 {
        return None;
    }
    if let Ok(Some(member)) = archive::get_chat_member(pool, chat_id, user_id).await
        && let Some(checked) = member.admin_checked_at
        && Utc::now() - checked < Duration::minutes(10)
    {
        return member.tg_admin_title;
    }

    let Ok(uid) = u64::try_from(user_id) else {
        return None;
    };
    let (is_admin, title) = match bot.get_chat_member(ChatId(chat_id), UserId(uid)).await {
        Ok(cm) => match cm.kind {
            ChatMemberKind::Owner(o) => {
                let badge = o
                    .custom_title
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "владелец".to_owned());
                (true, Some(badge))
            }
            ChatMemberKind::Administrator(a) => {
                let badge = a
                    .custom_title
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "админ".to_owned());
                (true, Some(badge))
            }
            _ => (false, None),
        },
        Err(_) => return None,
    };

    let _ =
        archive::update_member_admin_info(pool, chat_id, user_id, is_admin, title.as_deref()).await;
    title
}

struct BoundedWriter {
    buf: Vec<u8>,
    limit: usize,
}

impl BoundedWriter {
    fn new(limit: usize) -> Self {
        Self {
            buf: Vec::new(),
            limit,
        }
    }
}

impl tokio::io::AsyncWrite for BoundedWriter {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        data: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        if self.buf.len().saturating_add(data.len()) > self.limit {
            return std::task::Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "downloaded file exceeds size limit",
            )));
        }
        self.buf.extend_from_slice(data);
        std::task::Poll::Ready(Ok(data.len()))
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

pub async fn download_file_bytes(bot: &Bot, file_id: &str) -> Option<Vec<u8>> {
    let file = bot
        .get_file(teloxide::types::FileId(file_id.to_owned()))
        .await
        .ok()?;
    if (file.size as usize) > MAX_TELEGRAM_DOWNLOAD_BYTES {
        debug!(size = file.size, "skipping oversized Telegram file");
        return None;
    }
    let mut writer = BoundedWriter::new(MAX_TELEGRAM_DOWNLOAD_BYTES);
    bot.download_file(&file.path, &mut writer).await.ok()?;
    Some(writer.buf)
}

/// Convert Telegram `MessageEntity` list into serializable `QuoteEntity` items.
pub fn extract_quote_entities(msg: &Message) -> Vec<QuoteEntity> {
    let raw = msg.entities().or_else(|| msg.caption_entities());
    let Some(list) = raw else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(list.len());
    for ent in list {
        let kind = match &ent.kind {
            MessageEntityKind::Bold => QuoteEntityKind::Bold,
            MessageEntityKind::Italic => QuoteEntityKind::Italic,
            MessageEntityKind::Underline => QuoteEntityKind::Underline,
            MessageEntityKind::Strikethrough => QuoteEntityKind::Strikethrough,
            MessageEntityKind::Code => QuoteEntityKind::Code,
            MessageEntityKind::Pre { .. } => QuoteEntityKind::Pre,
            MessageEntityKind::Spoiler => QuoteEntityKind::Spoiler,
            MessageEntityKind::Blockquote | MessageEntityKind::ExpandableBlockquote => {
                QuoteEntityKind::Blockquote
            }
            MessageEntityKind::Mention
            | MessageEntityKind::Hashtag
            | MessageEntityKind::Cashtag
            | MessageEntityKind::BotCommand
            | MessageEntityKind::Url
            | MessageEntityKind::Email
            | MessageEntityKind::PhoneNumber
            | MessageEntityKind::TextLink { .. }
            | MessageEntityKind::TextMention { .. } => QuoteEntityKind::Link,
            MessageEntityKind::CustomEmoji { custom_emoji_id } => {
                QuoteEntityKind::CustomEmoji(custom_emoji_id.0.clone())
            }
        };
        out.push(QuoteEntity {
            offset_utf16: ent.offset,
            length_utf16: ent.length,
            kind,
        });
    }
    out
}

/// Extract UTF-8 byte ranges for code/pre/url entities so profanity detection skips code blocks and URLs.
pub fn extract_profanity_skip_ranges(text: &str, entities: &[QuoteEntity]) -> Vec<(usize, usize)> {
    let map = crate::render::painter::build_utf16_offset_map(text);
    let max_u16 = map.len().saturating_sub(1);
    let mut ranges = Vec::new();
    for ent in entities {
        if matches!(
            ent.kind,
            QuoteEntityKind::Code | QuoteEntityKind::Pre | QuoteEntityKind::Link
        ) {
            let s = map[ent.offset_utf16.min(max_u16)];
            let e = map[ent
                .offset_utf16
                .saturating_add(ent.length_utf16)
                .min(max_u16)];
            if s < e {
                ranges.push((s, e));
            }
        }
    }
    ranges
}

/// Extract normalized media type + (file_id, file_unique_id) for archival & media pool indexing.
pub fn extract_media_info(msg: &Message) -> (&'static str, Option<String>, Option<String>) {
    if let Some(photos) = msg.photo() {
        if let Some(best) = photos.last() {
            return (
                "photo",
                Some(best.file.id.0.clone()),
                Some(best.file.unique_id.0.clone()),
            );
        }
        return ("photo", None, None);
    }
    if let Some(anim) = msg.animation() {
        return (
            "animation",
            Some(anim.file.id.0.clone()),
            Some(anim.file.unique_id.0.clone()),
        );
    }
    if let Some(sticker) = msg.sticker() {
        // For quote rendering, prefer static thumbnail for animated/video stickers
        let fid = if sticker.is_animated() || sticker.is_video() {
            sticker
                .thumbnail
                .as_ref()
                .map(|t| t.file.id.0.clone())
                .unwrap_or_else(|| sticker.file.id.0.clone())
        } else {
            sticker.file.id.0.clone()
        };
        return ("sticker", Some(fid), Some(sticker.file.unique_id.0.clone()));
    }
    if let Some(video) = msg.video() {
        let fid = video
            .thumbnail
            .as_ref()
            .map(|t| t.file.id.0.clone())
            .unwrap_or_else(|| video.file.id.0.clone());
        return ("video", Some(fid), Some(video.file.unique_id.0.clone()));
    }
    if let Some(vn) = msg.video_note() {
        let fid = vn
            .thumbnail
            .as_ref()
            .map(|t| t.file.id.0.clone())
            .unwrap_or_else(|| vn.file.id.0.clone());
        return ("video_note", Some(fid), Some(vn.file.unique_id.0.clone()));
    }
    if let Some(voice) = msg.voice() {
        return (
            "voice",
            Some(voice.file.id.0.clone()),
            Some(voice.file.unique_id.0.clone()),
        );
    }
    if let Some(audio) = msg.audio() {
        return (
            "audio",
            Some(audio.file.id.0.clone()),
            Some(audio.file.unique_id.0.clone()),
        );
    }
    if let Some(doc) = msg.document() {
        return (
            "document",
            Some(doc.file.id.0.clone()),
            Some(doc.file.unique_id.0.clone()),
        );
    }
    ("text", None, None)
}
