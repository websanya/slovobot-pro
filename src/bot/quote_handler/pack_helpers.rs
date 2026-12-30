use std::collections::HashSet;
use std::time::Instant;

use teloxide::prelude::*;
use teloxide::types::{InlineKeyboardButton, InlineKeyboardMarkup, ThreadId};
use tracing::warn;
use unicode_segmentation::UnicodeSegmentation;

use crate::bot::telegram::download_file_bytes;
use crate::bot::{AppBot, AppState};
use crate::db::archive;
use crate::db::quotes::{self, QuoteSettings, StickerPackRow};
use crate::error::AppResult;
use crate::features::text::escape_html;
use crate::observability::{StickerPackOp, StickerPackOutcome};
use crate::render::assets::decode_rgba_bounded_async;
use crate::render::{
    QuoteBackdrop, QuoteBubbleInput, QuoteBubbleStyle, QuoteLayoutPreset, QuoteOutputFormat,
    QuoteRenderJob,
};

use super::packs::MAX_REGULAR_STICKERS_PER_PACK;
use super::render::{HydrateOptions, collect_twemoji_texts, hydrate_bubbles, message_to_archived};

const MAX_STICKER_EMOJIS: usize = 20;
pub(super) const MAX_PACK_TITLE_CHARS: usize = 64;

pub(super) const PACK_OWNER_NOTICE: &str = "Владельцем стикерпака в Telegram станет администратор, который нажмет кнопку создания (у него должен быть открыт диалог с ботом).";

pub(super) fn private_start_html(bot_username: &str, anonymous: bool) -> String {
    let name = escape_html(bot_username);
    let lead = if anonymous {
        format!(
            "Telegram не позволяет назначить анонимного администратора владельцем стикерпака.\n\
             Откройте ЛС с @{name}, нажмите /start и подтвердите создание кнопкой ниже."
        )
    } else {
        format!(
            "Чтобы создать стикерпак группы, сначала откройте ЛС с @{name} и нажмите /start (требование Telegram), затем нажмите кнопку создания ниже."
        )
    };
    format!("{lead}\n\n{PACK_OWNER_NOTICE}")
}

pub(super) fn private_start_pack_keyboard(
    bot_username: &str,
    create_label: String,
    token: &str,
) -> InlineKeyboardMarkup {
    let mut rows = Vec::new();
    if let Ok(url) = format!("https://t.me/{bot_username}?start=qpack_init").parse() {
        rows.push(vec![InlineKeyboardButton::url(
            "💬 Открыть ЛС с ботом",
            url,
        )]);
    }
    rows.push(vec![InlineKeyboardButton::callback(
        create_label,
        format!("qpack:new:{token}"),
    )]);
    InlineKeyboardMarkup::new(rows)
}

/// Resolves a single human quote author for `/qs` and `/qpack new` uniformly:
/// returns `None` when `archive_texts = FALSE`, for multi-author quote contexts,
/// for arbitrary Telegram stickers, for forwards/channel posts, and for bots/service UIDs.
pub(super) async fn resolve_pack_quote_author(
    state: &AppState,
    chat_id: i64,
    replied: &Message,
) -> Option<i64> {
    use crate::db::quotes;
    if !state
        .chat_settings()
        .archive_texts_enabled(chat_id)
        .await
        .unwrap_or(false)
    {
        return None;
    }
    let pool = state.db.pool();
    match quotes::get_quote_sticker_context(pool, chat_id, replied.id.0).await {
        Ok(Some(ctx)) => {
            let msg_ids: Vec<i32> = ctx
                .payload_json
                .get("message_ids")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_i64().and_then(|n| i32::try_from(n).ok()))
                        .collect()
                })
                .unwrap_or_default();
            if msg_ids.len() == 1 {
                return quotes::resolve_single_quote_author_from_db(
                    pool,
                    chat_id,
                    Some(msg_ids[0]),
                )
                .await;
            }
            if msg_ids.len() > 1 {
                let mut author: Option<i64> = None;
                for mid in msg_ids {
                    let a = quotes::resolve_single_quote_author_from_db(pool, chat_id, Some(mid))
                        .await?;
                    if author.is_some_and(|prev| prev != a) {
                        return None;
                    }
                    author = Some(a);
                }
                return author;
            }
            let bubble_senders = ctx
                .payload_json
                .get("fallback_bubbles")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .map(|b| b.get("sender_id").and_then(|s| s.as_i64()))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            quotes::single_human_author_id(bubble_senders)
        }
        Ok(None) => {
            if replied.sticker().is_some()
                || replied.sender_chat.is_some()
                || replied.forward_origin().is_some()
            {
                return None;
            }
            if let Some(a) =
                quotes::resolve_single_quote_author_from_db(pool, chat_id, Some(replied.id.0)).await
            {
                return Some(a);
            }
            // Fallback only when the message row has not been ingested yet (never if redacted).
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE chat_id = $1 AND message_id = $2)",
            )
            .bind(chat_id)
            .bind(replied.id.0)
            .fetch_one(pool)
            .await
            .unwrap_or(true);
            if exists {
                return None;
            }
            quotes::single_human_author_id([replied
                .from
                .as_ref()
                .filter(|u| !u.is_bot)
                .map(|u| u.id.0 as i64)])
        }
        Err(err) => {
            tracing::warn!(chat_id, message_id = replied.id.0, error = %err, "get_quote_sticker_context failed");
            None
        }
    }
}

/// Источник данных для стикера цитаты: готовый кадр или переполнение высокой цитаты.
pub(super) enum PreparedStickerSource {
    Ready {
        webp_bytes: Vec<u8>,
        source_emoji: Option<String>,
    },
    QuoteOverflow {
        squeezed_webp: Vec<u8>,
        source_emoji: Option<String>,
        bubbles: Vec<QuoteBubbleInput>,
        style: QuoteBubbleStyle,
        backdrop: QuoteBackdrop,
    },
}

pub(super) async fn prepare_sticker_source(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    replied: &Message,
    settings: &QuoteSettings,
) -> Result<(Vec<u8>, Option<String>), String> {
    match prepare_sticker_source_inspected(bot, state, chat_id, replied, settings).await {
        Ok(PreparedStickerSource::Ready {
            webp_bytes,
            source_emoji,
        }) => Ok((webp_bytes, source_emoji)),
        Ok(PreparedStickerSource::QuoteOverflow { squeezed_webp, .. }) => Ok((squeezed_webp, None)),
        Err(err) => Err(err),
    }
}

pub(super) async fn prepare_sticker_source_inspected(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    replied: &Message,
    settings: &QuoteSettings,
) -> Result<PreparedStickerSource, String> {
    let _permit = state
        .renderer
        .try_admit()
        .map_err(|_| super::render::QUOTE_BUSY.to_owned())?;
    prepare_sticker_source_inspected_with_permit(bot, state, chat_id, replied, settings).await
}

pub(super) async fn prepare_sticker_source_inspected_with_permit(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    replied: &Message,
    settings: &QuoteSettings,
) -> Result<PreparedStickerSource, String> {
    if let Some(sticker) = replied.sticker() {
        if sticker.is_animated() || sticker.is_video() {
            return Err(
                "В стикерпак цитат можно добавлять только статические стикеры, фото или текстовые цитаты."
                    .to_owned(),
            );
        }
        let raw = download_file_bytes(bot, &state.metrics, &sticker.file.id.0)
            .await
            .ok_or_else(|| "Не удалось скачать стикер.".to_owned())?;
        let img = decode_rgba_bounded_async(raw)
            .await
            .ok_or_else(|| "Стикер слишком большой или в неподдерживаемом формате.".to_owned())?;
        let bytes = tokio::task::spawn_blocking(move || {
            crate::render::encode::encode_webp_sticker(&img, true, false)
        })
        .await
        .map_err(|_| "Не удалось обработать стикер.".to_owned())?
        .map_err(|_| "Не удалось обработать стикер.".to_owned())?
        .0;
        return Ok(PreparedStickerSource::Ready {
            webp_bytes: bytes,
            source_emoji: sticker.emoji.clone(),
        });
    }

    // Direct photo or JPEG/PNG image document without text caption -> save raw 512px sticker (1:1 with @QuotLyBot)
    if is_caption_empty_or_emoji_only(replied.caption()) {
        if let Some(photos) = replied.photo()
            && let Some(best) = photos.iter().max_by_key(|p| p.width)
        {
            let raw = download_file_bytes(bot, &state.metrics, &best.file.id.0)
                .await
                .ok_or_else(|| "Не удалось скачать изображение.".to_owned())?;
            let img = decode_rgba_bounded_async(raw).await.ok_or_else(|| {
                "Изображение слишком большое или имеет неподдерживаемый формат.".to_owned()
            })?;
            let bytes = tokio::task::spawn_blocking(move || {
                crate::render::encode::encode_webp_sticker(&img, true, true)
            })
            .await
            .map_err(|_| "Не удалось подготовить фото для стикерпака.".to_owned())?
            .map_err(|_| "Не удалось подготовить фото для стикерпака.".to_owned())?
            .0;
            return Ok(PreparedStickerSource::Ready {
                webp_bytes: bytes,
                source_emoji: replied.caption().map(str::to_owned),
            });
        }

        if let Some(doc) = replied.document()
            && let Some(mime) = doc.mime_type.as_ref()
            && matches!(mime.as_ref(), "image/jpeg" | "image/png")
        {
            let raw = download_file_bytes(bot, &state.metrics, &doc.file.id.0)
                .await
                .ok_or_else(|| "Не удалось скачать файл изображения.".to_owned())?;
            let img = decode_rgba_bounded_async(raw).await.ok_or_else(|| {
                "Изображение слишком большое или имеет неподдерживаемый формат.".to_owned()
            })?;
            let bytes = tokio::task::spawn_blocking(move || {
                crate::render::encode::encode_webp_sticker(&img, true, true)
            })
            .await
            .map_err(|_| "Не удалось подготовить файл для стикерпака.".to_owned())?
            .map_err(|_| "Не удалось подготовить файл для стикерпака.".to_owned())?
            .0;
            return Ok(PreparedStickerSource::Ready {
                webp_bytes: bytes,
                source_emoji: replied.caption().map(str::to_owned),
            });
        }
    }

    // Fallback superset: render the replied message directly as a quote sticker at strict 512px max edge
    let mut archived = match archive::get_message(state.db.pool(), chat_id.0, replied.id.0).await {
        Ok(Some(row)) => row,
        _ => message_to_archived(replied),
    };
    if replied.animation().is_some() || replied.sticker().is_some() {
        let fresh = message_to_archived(replied);
        // file_id присваиваем всегда: если у свежего сообщения нет миниатюры,
        // устаревший file_id обнулится и не останется сырым MP4 или .tgs.
        archived.file_id = fresh.file_id;
        if archived.special_payload.is_none() {
            archived.special_payload = fresh.special_payload;
        }
    }
    let include_media = settings.include_media
        || replied.photo().is_some()
        || replied.document().is_some()
        || replied.animation().is_some()
        || replied.sticker().is_some();
    let bubbles = hydrate_bubbles(
        bot,
        state,
        &[archived],
        HydrateOptions {
            include_reply: settings.include_reply,
            include_media,
            text_only: false,
            allow_album_collage: include_media,
            fetch_albums_from_db: true,
            show_role_badge: settings.show_role_badge,
            show_topic_badge: settings.show_topic_badge,
            first_quote_override: None,
            show_avatar: true,
        },
    )
    .await;
    let twemoji_texts = collect_twemoji_texts(&bubbles);
    let twemoji_map = state
        .assets
        .prefetch_twemojis_for_texts(twemoji_texts)
        .await;
    let overflow_bubbles = bubbles.clone();
    let render_started = Instant::now();
    let (rendered, inspection) = match state
        .renderer
        .render_inspected(QuoteRenderJob {
            messages: bubbles,
            scale: state.cfg.quotes.default_scale.clamp(1.0, 4.0),
            style: QuoteBubbleStyle::from_db(&settings.bubble_style),
            output_format: QuoteOutputFormat::WebpSticker {
                exact_512_edge: true,
            },
            show_role_badge: settings.show_role_badge,
            show_topic_badge: settings.show_topic_badge,
            smart_crop: settings.smart_crop,
            show_avatar: true,
            layout_preset: QuoteLayoutPreset::default(),
            twemoji_map,
        })
        .await
    {
        Ok(rendered) => {
            state
                .metrics
                .record_quote_render_ms(render_started.elapsed().as_millis() as u64);
            rendered
        }
        Err(_) => {
            state.metrics.record_quote_render_failure();
            return Err("Не удалось сделать цитату для стикерпака.".to_owned());
        }
    };

    if inspection.fits_readability_budget {
        return Ok(PreparedStickerSource::Ready {
            webp_bytes: rendered.bytes,
            source_emoji: None,
        });
    }

    Ok(PreparedStickerSource::QuoteOverflow {
        squeezed_webp: rendered.bytes,
        source_emoji: None,
        bubbles: overflow_bubbles,
        style: QuoteBubbleStyle::from_db(&settings.bubble_style),
        backdrop: QuoteBackdrop::from_db(&settings.backdrop_style),
    })
}

pub(super) enum AtomicAddOutcome {
    Added {
        live_count: i32,
        pack_title: String,
        added_stickers: Vec<teloxide::types::Sticker>,
    },
    Failed {
        err: String,
        rolled_back: bool,
        live_count: Option<i32>,
    },
}

/// Чистая валидация плана отката частичного добавления стикеров.
///
/// Правила fail-closed:
/// - снимок уникальных id до добавления обязателен (`pre_unique_ids`), иначе
///   позиционный откат по индексу в списке стикеров запрещен;
/// - список целей не короче фактически добавленных стикеров, иначе снимок
///   устарел и откат по нему небезопасен.
pub(super) fn rollback_targets_valid(
    pre_unique_ids: Option<&std::collections::HashSet<String>>,
    targets: &[String],
    added: usize,
) -> bool {
    pre_unique_ids.is_some() && targets.len() >= added
}

pub(super) async fn add_stickers_atomic_with_rollback(
    bot: &AppBot,
    state: &AppState,
    pack: &mut StickerPackRow,
    items: &[Vec<u8>],
    emoji_list: &[String],
    pre_unique_ids: Option<&std::collections::HashSet<String>>,
) -> AtomicAddOutcome {
    let mut added = 0usize;
    let mut first_err: Option<String> = None;
    for bytes in items {
        let sticker = teloxide::types::InputSticker {
            sticker: teloxide::types::InputFile::memory(bytes.clone()).file_name("quote.webp"),
            format: teloxide::types::StickerFormat::Static,
            emoji_list: emoji_list.to_vec(),
            mask_position: None,
            keywords: vec![],
        };
        match bot
            .add_sticker_to_set(
                teloxide::types::UserId(pack.owner_user_id as u64),
                &pack.pack_name,
                sticker,
            )
            .await
        {
            Ok(_) => {
                added += 1;
                state
                    .metrics
                    .record_sticker_pack_op(StickerPackOp::Add, StickerPackOutcome::Ok);
            }
            Err(err) => {
                state.metrics.record_telegram_error(&err);
                state
                    .metrics
                    .record_sticker_pack_op(StickerPackOp::Add, StickerPackOutcome::Error);
                if first_err.is_none() {
                    first_err = Some(err.to_string());
                }
                break;
            }
        }
    }

    let Some(err) = first_err else {
        return match bot.get_sticker_set(&pack.pack_name).await {
            Ok(set) => {
                let live_count = set.stickers.len() as i32;
                pack.pack_title = set.title.clone();
                let _ =
                    quotes::sync_pack_state(state.db.pool(), pack.id, live_count, Some(&set.title))
                        .await;
                let added_stickers: Vec<teloxide::types::Sticker> = match pre_unique_ids {
                    Some(pre) => set
                        .stickers
                        .iter()
                        .filter(|st| !pre.contains(&st.file.unique_id.0))
                        .cloned()
                        .collect(),
                    None => set
                        .stickers
                        .iter()
                        .skip(set.stickers.len().saturating_sub(added))
                        .cloned()
                        .collect(),
                };
                AtomicAddOutcome::Added {
                    live_count,
                    pack_title: set.title,
                    added_stickers,
                }
            }
            Err(err) => {
                state.metrics.record_telegram_error(&err);
                let live_count = pack.sticker_count + added as i32;
                let _ = quotes::sync_pack_state(state.db.pool(), pack.id, live_count, None).await;
                AtomicAddOutcome::Added {
                    live_count,
                    pack_title: pack.pack_title.clone(),
                    added_stickers: Vec::new(),
                }
            }
        };
    };

    if added == 0 {
        if is_stickerset_full(&err) || is_stickerset_invalid(&err) || is_owner_unavailable(&err) {
            return AtomicAddOutcome::Failed {
                err,
                rolled_back: true,
                live_count: None,
            };
        }
        let Some(pre) = pre_unique_ids else {
            let lower = err.to_lowercase();
            let ambiguous = lower.contains("timed out")
                || lower.contains("timeout")
                || lower.contains("error sending request")
                || lower.contains("connection")
                || lower.contains("broken pipe")
                || lower.contains("eof")
                || lower.contains("reset");
            return AtomicAddOutcome::Failed {
                err,
                rolled_back: !ambiguous,
                live_count: None,
            };
        };
        match bot.get_sticker_set(&pack.pack_name).await {
            Ok(set) => {
                let orphans: Vec<String> = set
                    .stickers
                    .iter()
                    .filter(|st| !pre.contains(&st.file.unique_id.0))
                    .map(|st| st.file.id.0.clone())
                    .collect();
                if orphans.is_empty() {
                    let live_count = set.stickers.len() as i32;
                    let _ =
                        quotes::sync_pack_state(state.db.pool(), pack.id, live_count, None).await;
                    return AtomicAddOutcome::Failed {
                        err,
                        rolled_back: true,
                        live_count: Some(live_count),
                    };
                }
                let mut all_deleted = true;
                let mut deleted = 0usize;
                for sid in &orphans {
                    if bot.delete_sticker_from_set(sid).await.is_err() {
                        all_deleted = false;
                        break;
                    }
                    deleted += 1;
                }
                let live_count = set.stickers.len() as i32 - deleted as i32;
                let _ = quotes::sync_pack_state(state.db.pool(), pack.id, live_count, None).await;
                if all_deleted && deleted == orphans.len() {
                    return AtomicAddOutcome::Failed {
                        err,
                        rolled_back: true,
                        live_count: Some(live_count),
                    };
                }
                warn!(
                    chat_id = pack.chat_id,
                    pack = %pack.pack_name,
                    remaining = orphans.len() - deleted,
                    "failed rolling back partially added quote series stickers"
                );
                AtomicAddOutcome::Failed {
                    err,
                    rolled_back: false,
                    live_count: Some(live_count),
                }
            }
            Err(e) => {
                state.metrics.record_telegram_error(&e);
                AtomicAddOutcome::Failed {
                    err,
                    rolled_back: false,
                    live_count: None,
                }
            }
        }
    } else {
        let mut rolled_back = true;
        let mut deleted = 0usize;
        match bot.get_sticker_set(&pack.pack_name).await {
            Ok(set) => {
                // Позиционный откат по индексу в списке стикеров запрещен: цели
                // отката берутся только из снимка уникальных id до добавления.
                let targets: Vec<String> = match pre_unique_ids {
                    Some(pre) => set
                        .stickers
                        .iter()
                        .filter(|st| !pre.contains(&st.file.unique_id.0))
                        .map(|st| st.file.id.0.clone())
                        .collect(),
                    None => Vec::new(),
                };
                if rollback_targets_valid(pre_unique_ids, &targets, added) {
                    for sid in &targets {
                        if bot.delete_sticker_from_set(sid).await.is_err() {
                            rolled_back = false;
                            break;
                        }
                        deleted += 1;
                    }
                    if deleted < added {
                        rolled_back = false;
                    }
                } else {
                    warn!(
                        chat_id = pack.chat_id,
                        pack = %pack.pack_name,
                        added = added,
                        targets = targets.len(),
                        has_snapshot = usize::from(pre_unique_ids.is_some()),
                        "rollback rejected: missing pre-add snapshot or stale short target list"
                    );
                    rolled_back = false;
                }
            }
            Err(e) => {
                state.metrics.record_telegram_error(&e);
                rolled_back = false;
            }
        }
        let remaining = added.saturating_sub(deleted);
        if !rolled_back {
            warn!(
                chat_id = pack.chat_id,
                pack = %pack.pack_name,
                remaining = remaining,
                "failed rolling back partially added quote series stickers"
            );
        }
        let live_count = if rolled_back {
            match bot.get_sticker_set(&pack.pack_name).await {
                Ok(set) => set.stickers.len() as i32,
                Err(e) => {
                    state.metrics.record_telegram_error(&e);
                    pack.sticker_count + remaining as i32
                }
            }
        } else {
            pack.sticker_count + remaining as i32
        };
        let _ = quotes::sync_pack_state(state.db.pool(), pack.id, live_count, None).await;
        AtomicAddOutcome::Failed {
            err,
            rolled_back,
            live_count: Some(live_count),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn send_pack_full_prompt(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<teloxide::types::MessageId>,
    pack: &StickerPackRow,
    next_idx: i32,
    token: &str,
) -> AppResult<()> {
    let html = format!(
        "📦 <b>Стикерпак чата заполнен ({}/{MAX_REGULAR_STICKERS_PER_PACK})</b>\n\
         Текущий пак #{}: <a href=\"https://t.me/addstickers/{}\">{}</a>\n\n\
         Telegram ограничивает стикерпак {MAX_REGULAR_STICKERS_PER_PACK} стикерами. Выберите действие:\n\
         • удалите лишние стикеры командой <code>/qd</code> (в ответ на стикер из пака);\n\
         • переключитесь на другой пак командой <code>/qpack</code>;\n\
         • или создайте стикерпак #{next_idx} кнопкой ниже (или ответом <code>/qpack new [название]</code>).",
        pack.sticker_count,
        pack.pack_index,
        escape_html(&pack.pack_name),
        escape_html(&pack.pack_title),
    );
    let html = format!("{html}\n\n{PACK_OWNER_NOTICE}");
    let kb = InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::callback(
        format!("➕ Создать стикерпак #{next_idx}"),
        format!("qpack:new:{token}"),
    )]]);
    state
        .outbound
        .enqueue_ephemeral_markup_html(bot, state, chat_id, thread_id, reply_to, html, kb);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn send_deleted_pack_prompt(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<teloxide::types::MessageId>,
    pack: &StickerPackRow,
    next_idx: i32,
    token: &str,
) -> AppResult<()> {
    let html = format!(
        "⚠️ Активный стикерпак #{} («{}») был удален в Telegram.\n\
         Нажмите кнопку ниже, чтобы создать стикерпак #{next_idx} с этим стикером, или переключитесь на другой пак через <code>/qpack</code>.",
        pack.pack_index,
        escape_html(&pack.pack_title),
    );
    let html = format!("{html}\n\n{PACK_OWNER_NOTICE}");
    let kb = InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::callback(
        format!("➕ Создать стикерпак #{next_idx}"),
        format!("qpack:new:{token}"),
    )]]);
    state
        .outbound
        .enqueue_ephemeral_markup_html(bot, state, chat_id, thread_id, reply_to, html, kb);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn send_owner_unreachable_prompt(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<teloxide::types::MessageId>,
    pack: &StickerPackRow,
    next_idx: i32,
    token: &str,
) -> AppResult<()> {
    let html = format!(
        "⚠️ Telegram не разрешает добавлять новые стикеры в пак #{} (<a href=\"https://t.me/addstickers/{}\">{}</a>): аккаунт его владельца удален или заблокировал бота.\n\
         Удаление (<code>/qd</code>), переименование (<code>/qpack rename</code>) и сортировка (<code>/qpos</code>) для него по-прежнему работают, а для новых стикеров можно создать стикерпак #{next_idx} кнопкой ниже.",
        pack.pack_index,
        escape_html(&pack.pack_name),
        escape_html(&pack.pack_title),
    );
    let html = format!("{html}\n\n{PACK_OWNER_NOTICE}");
    let kb = InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::callback(
        format!("➕ Создать стикерпак #{next_idx}"),
        format!("qpack:new:{token}"),
    )]]);
    state
        .outbound
        .enqueue_ephemeral_markup_html(bot, state, chat_id, thread_id, reply_to, html, kb);
    Ok(())
}

pub(super) fn is_stickerset_full(err_text: &str) -> bool {
    let u = err_text.to_uppercase();
    u.contains("STICKERS_TOO_MUCH")
        || u.contains("TOO_MUCH")
        || u.contains("TOO MANY")
        || u.contains("STICKER SET FULL")
}

pub(super) fn is_stickerset_invalid(err_text: &str) -> bool {
    err_text.to_uppercase().contains("STICKERSET_INVALID")
}

pub(super) fn is_sticker_not_found(err_text: &str) -> bool {
    let u = err_text.to_uppercase();
    u.contains("STICKER_INVALID") || u.contains("STICKERSET_INVALID") || u.contains("NOT FOUND")
}

pub(super) fn is_owner_unavailable(err_text: &str) -> bool {
    let u = err_text.to_uppercase();
    u.contains("PEER_ID_INVALID")
        || u.contains("USER_ID_INVALID")
        || u.contains("USER_IS_DEACTIVATED")
        || u.contains("BOT WAS BLOCKED")
        || u.contains("HAVE NO ACCESS TO THE USER")
        || u.contains("USER NOT FOUND")
        || u.contains("CAN'T INITIATE CONVERSATION")
}

pub(super) fn is_title_invalid(err_text: &str) -> bool {
    let u = err_text.to_uppercase();
    u.contains("STICKERSET_TITLE_INVALID") || u.contains("TITLE_INVALID")
}

pub(super) fn parse_pack_name_arg(raw: &str) -> Option<String> {
    let token = raw
        .split_whitespace()
        .next()?
        .trim_matches(|c| matches!(c, '<' | '>' | '"' | '\'' | '(' | ')'));
    if token.is_empty() {
        return None;
    }

    let lower = token.to_ascii_lowercase();
    let stripped = if let Some(pos) = lower.find("addstickers/") {
        &token[pos + "addstickers/".len()..]
    } else if lower.contains("://") || lower.starts_with("t.me/") || lower.starts_with("telegram.")
    {
        return None;
    } else {
        token
    };

    let clean = stripped.split(['?', '#', '/']).next().unwrap_or("").trim();

    if clean.is_empty() || clean.len() > 64 {
        return None;
    }
    let mut chars = clean.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    if !clean.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    Some(clean.to_owned())
}

pub(super) fn make_pack_name(chat_id: i64, index: i64, bot_username: &str) -> String {
    let prefix = if chat_id < 0 {
        format!("g{}", chat_id.unsigned_abs())
    } else {
        format!("u{chat_id}")
    };
    let clean_bot: String = bot_username
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    let candidate = format!("{prefix}_p{index}_by_{clean_bot}");
    // Telegram pack name max length is 64 chars
    if candidate.len() <= 64 {
        candidate
    } else {
        let suffix = format!("_p{index}_by_{clean_bot}");
        let keep = 64usize.saturating_sub(suffix.len()).max(2);
        format!("{}{}", &prefix[..keep.min(prefix.len())], suffix)
    }
}

pub(super) fn build_default_pack_title(
    chat_title: &str,
    pack_index: i32,
    bot_username: &str,
) -> String {
    let clean_chat: String = chat_title
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_owned();
    let base_chat = if clean_chat.is_empty() {
        "Цитаты чата"
    } else {
        clean_chat.as_str()
    };

    let long_suffix = format!(" · цитаты #{pack_index} (@{bot_username})");
    let suffix = if long_suffix.chars().count() <= MAX_PACK_TITLE_CHARS - 8 {
        long_suffix
    } else {
        format!(" #{pack_index} (@{bot_username})")
    };

    let suffix_len = suffix.chars().count();
    if suffix_len >= MAX_PACK_TITLE_CHARS {
        return suffix.chars().take(MAX_PACK_TITLE_CHARS).collect();
    }
    let max_prefix = MAX_PACK_TITLE_CHARS - suffix_len;
    let prefix: String = base_chat.chars().take(max_prefix).collect();
    let prefix = prefix.trim_end();
    if prefix.is_empty() {
        format!("Чат{suffix}")
            .chars()
            .take(MAX_PACK_TITLE_CHARS)
            .collect()
    } else {
        format!("{prefix}{suffix}")
    }
}

pub(super) fn sanitize_custom_pack_title(raw: &str) -> Result<String, String> {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let len = cleaned.chars().count();
    if len == 0 {
        return Err("Укажите новое название стикерпака (от 1 до 64 символов).".to_owned());
    }
    if len > MAX_PACK_TITLE_CHARS {
        return Err(format!(
            "Название слишком длинное ({len}/{MAX_PACK_TITLE_CHARS} символов). Сократите его до {MAX_PACK_TITLE_CHARS} символов."
        ));
    }
    Ok(cleaned)
}

pub(super) fn parse_rename_args(rest: &str) -> (Option<i32>, &str) {
    let trimmed = rest.trim();
    if let Some(after_hash) = trimmed.strip_prefix('#')
        && let Some((num_part, title_part)) = after_hash.split_once(char::is_whitespace)
        && let Ok(idx) = num_part.parse::<i32>()
        && idx > 0
    {
        return (Some(idx), title_part.trim());
    }
    (None, trimmed)
}

use crate::features::text::is_emoji_grapheme;

pub(super) fn is_caption_empty_or_emoji_only(caption: Option<&str>) -> bool {
    let Some(text) = caption else {
        return true;
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    trimmed
        .graphemes(true)
        .filter(|g| !g.chars().all(char::is_whitespace))
        .all(is_emoji_grapheme)
}

pub(super) fn extract_emoji_list(
    args: &str,
    source_emoji: Option<&str>,
    fallback: &str,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for input in [Some(args), source_emoji].into_iter().flatten() {
        for g in input.graphemes(true) {
            if is_emoji_grapheme(g) && seen.insert(g.to_owned()) {
                out.push(g.to_owned());
                if out.len() >= MAX_STICKER_EMOJIS {
                    return out;
                }
            }
        }
    }

    if out.is_empty() {
        for g in fallback.graphemes(true) {
            if is_emoji_grapheme(g) && seen.insert(g.to_owned()) {
                out.push(g.to_owned());
                if out.len() >= MAX_STICKER_EMOJIS {
                    break;
                }
            }
        }
    }

    if out.is_empty() {
        out.push("💜".to_owned());
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::rollback_targets_valid;

    fn snapshot(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    fn target_ids(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    #[test]
    fn rollback_refuses_positional_fallback_without_snapshot() {
        // Снимок до добавления отсутствует: откат по позиции запрещен.
        let targets = target_ids(&["s1", "s2"]);
        assert!(!rollback_targets_valid(None, &targets, 2));
        let empty: Vec<String> = Vec::new();
        assert!(!rollback_targets_valid(None, &empty, 0));
    }

    #[test]
    fn rollback_refuses_stale_short_target_list() {
        // Снимок устарел: целей меньше, чем добавленных стикеров.
        let pre = snapshot(&["old1", "old2"]);
        let targets = target_ids(&["new1"]);
        assert!(!rollback_targets_valid(Some(&pre), &targets, 2));
    }

    #[test]
    fn rollback_accepts_complete_target_list() {
        // Снимок есть и покрывает всех добавленных: откат разрешен.
        let pre = snapshot(&["old1", "old2"]);
        let exact = target_ids(&["new1", "new2"]);
        assert!(rollback_targets_valid(Some(&pre), &exact, 2));
        let longer = target_ids(&["new1", "new2", "new3"]);
        assert!(rollback_targets_valid(Some(&pre), &longer, 2));
    }
}
