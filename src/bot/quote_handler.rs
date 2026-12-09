use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use chrono::{Duration as ChronoDuration, Utc};
use dashmap::DashMap;
use dashmap::mapref::entry::Entry;
use futures_util::stream::{self, StreamExt};
use image::RgbaImage;
use rand::RngExt;
use teloxide::payloads::{
    AnswerCallbackQuerySetters, EditMessageTextSetters, SendMessageSetters, SendStickerSetters,
};
use teloxide::prelude::*;
use teloxide::types::{
    ChatMemberKind, CustomEmojiId, FileId, InlineKeyboardButton, InlineKeyboardMarkup, InputFile,
    InputSticker, LinkPreviewOptions, MessageOrigin, ParseMode, ReplyParameters, StickerFormat,
    ThreadId,
};
use tokio::sync::Mutex;
use tokio::task::AbortHandle;
use tracing::{debug, warn};
use unicode_segmentation::UnicodeSegmentation;

use crate::bot::commands::{QuoteFlagOutput, parse_quote_flags};
use crate::bot::telegram::{
    GROUP_ANONYMOUS_BOT_ID, convert_message_entities, download_file_bytes, extract_media_info,
    extract_quote_entities, extract_special_card, is_chat_admin, is_forum_chat,
    is_message_from_chat_admin, is_thread_not_found, resolve_role_badge, send_html,
    send_png_document, send_png_photo, send_webp_sticker,
};
use crate::bot::{AppBot, AppState};
use crate::db::archive::{self, ArchivedMessage, UserRow};
use crate::db::quotes::{
    self, LinkPackOutcome, QuoteSettings, StickerPackRow, StickerUsageRow, TopPackUsageRow,
};
use crate::error::AppResult;
use crate::features::stats::effective_reply_parent;
use crate::features::text::escape_html;
use crate::render::assets::{
    AVATAR_CACHE_MAX_EDGE, CEMOJI_CACHE_MAX_EDGE, CachedImageLookup, decode_rgba_bounded_async,
};
use crate::render::{
    PartialQuoteMode, QuoteBackdrop, QuoteBubbleInput, QuoteBubbleStyle, QuoteEntity,
    QuoteEntityKind, QuoteOutputFormat, QuoteRenderJob, QuoteReplyPreview, QuoteSpecialCard,
    QuotedFragment,
};

pub struct PendingForwardBatch {
    pub items: Vec<ArchivedMessage>,
    pub first_seen: Instant,
    pub timer: AbortHandle,
    pub last_msg_id: teloxide::types::MessageId,
}

/// Short-lived encoded sticker payload awaiting explicit admin confirmation to create pack #N+1.
#[derive(Clone)]
pub struct PendingPackCreation {
    pub chat_id: i64,
    pub chat_title: String,
    pub webp_bytes: Vec<u8>,
    pub emoji_list: Vec<String>,
    pub source_message_id: Option<i32>,
    pub custom_title: Option<String>,
}

/// Short-lived external stickerpack import request awaiting explicit admin confirmation.
#[derive(Clone)]
pub struct PendingPackImport {
    pub chat_id: i64,
    pub chat_title: String,
    pub source_pack_name: String,
    pub source_pack_title: String,
}

const MAX_REGULAR_STICKERS_PER_PACK: i32 = 120;
const MAX_CREATE_STICKER_SET_BATCH: usize = 50;
const RECONCILE_STICKER_THRESHOLD: i32 = 118;
const MAX_STICKER_EMOJIS: usize = 20;
const MAX_PACK_TITLE_CHARS: usize = 64;
const QTOP_SEND_COOLDOWN_SECS: u64 = 15;

static QTOP_SEND_COOLDOWNS: OnceLock<DashMap<i64, Instant>> = OnceLock::new();

/// Handle `/q` command in group or DM.
pub async fn handle_quote_command(
    bot: &AppBot,
    state: &AppState,
    msg: &Message,
    args: &str,
) -> AppResult<()> {
    let chat_id = msg.chat.id;
    let thread_id = msg.thread_id;

    let Some(replied) = msg.reply_to_message() else {
        let hint = if msg.chat.is_private() {
            "Перешлите мне одно или несколько сообщений (или ответьте /q на сообщение), чтобы сделать цитату 💬"
        } else {
            "Ответьте командой <code>/q</code> на сообщение (или выделите часть текста для частичной цитаты в рамке) 💬\n\
             Примеры: <code>/q</code>, <code>/q 3</code>, <code>/q -2</code>, <code>/q r</code>, <code>/q m c</code>, <code>/q t</code>, <code>/q i</code>, <code>/q s</code>, <code>/q p s3</code>"
        };
        send_html(bot, chat_id, thread_id, Some(msg.id), hint).await?;
        return Ok(());
    };

    let settings =
        quotes::get_or_default_settings(state.db.pool(), chat_id.0, state.cfg.quotes.default_scale)
            .await?;
    let flags = parse_quote_flags(args, &settings, state.cfg.quotes.max_messages);
    let filter_by_thread = is_forum_chat(&msg.chat);

    // Collect target messages from PostgreSQL archive (including single-message /q r lookup so nested reply_to is preserved!)
    let archived_list = if flags.count == 1 || flags.count == -1 {
        match archive::get_message(state.db.pool(), chat_id.0, replied.id.0).await? {
            Some(row) => vec![row],
            None => vec![message_to_archived(replied)],
        }
    } else if flags.count > 1 {
        let rows = archive::get_messages_forward(
            state.db.pool(),
            chat_id.0,
            replied.id.0,
            filter_by_thread,
            replied.thread_id.map(|t| t.0.0),
            i64::from(flags.count),
        )
        .await?;
        if rows.is_empty() {
            vec![message_to_archived(replied)]
        } else {
            rows
        }
    } else {
        let rows = archive::get_messages_backward(
            state.db.pool(),
            chat_id.0,
            replied.id.0,
            filter_by_thread,
            replied.thread_id.map(|t| t.0.0),
            i64::from(flags.count.unsigned_abs()),
        )
        .await?;
        if rows.is_empty() {
            vec![message_to_archived(replied)]
        } else {
            rows
        }
    };

    let partial_mode = PartialQuoteMode::from_db(&settings.partial_quote_mode);
    let first_quote_override = if flags.count.abs() == 1 && partial_mode != PartialQuoteMode::Off {
        msg.quote().filter(|q| !q.text.trim().is_empty()).map(|q| {
            (
                partial_mode,
                QuotedFragment {
                    text: q.text.clone(),
                    entities: convert_message_entities(&q.entities),
                },
            )
        })
    } else {
        None
    };

    let single_album_auto = flags.count.abs() == 1
        && !flags.text_only
        && archived_list
            .first()
            .and_then(|m| m.media_group_id.as_deref())
            .is_some();

    let bubbles = hydrate_bubbles(
        bot,
        state,
        &archived_list,
        HydrateOptions {
            include_reply: flags.include_reply,
            include_media: flags.include_media,
            text_only: flags.text_only,
            allow_album_collage: !flags.text_only && (flags.include_media || single_album_auto),
            fetch_albums_from_db: true,
            show_role_badge: settings.show_role_badge,
            show_topic_badge: settings.show_topic_badge,
            first_quote_override,
        },
    )
    .await;

    let output_format = match flags.output_mode {
        QuoteFlagOutput::Sticker => QuoteOutputFormat::WebpSticker {
            exact_512_edge: false,
        },
        QuoteFlagOutput::PngDocument => QuoteOutputFormat::PngImage,
        QuoteFlagOutput::BackdropPhoto => QuoteOutputFormat::BackdropPhoto {
            backdrop: flags.backdrop,
        },
        QuoteFlagOutput::StoryPhoto => QuoteOutputFormat::StoryPhoto {
            backdrop: flags.backdrop,
        },
    };

    render_and_send_quote(
        bot,
        state,
        chat_id,
        thread_id,
        Some(msg.id),
        bubbles,
        flags.scale,
        flags.style,
        output_format,
        settings.show_role_badge,
        settings.show_topic_badge,
        flags.smart_crop,
    )
    .await
}

/// Queue a DM forwarded message into a short debounce window so consecutive forwards
/// merge into a single multi-bubble quote sticker with zero pre-debounce network delay!
pub async fn enqueue_dm_forwarded_quote(
    bot: AppBot,
    state: AppState,
    msg: &Message,
) -> AppResult<()> {
    let chat_id = msg.chat.id;
    let user_id = msg
        .from
        .as_ref()
        .map(|u| u.id.0 as i64)
        .unwrap_or(chat_id.0);

    let archived = message_to_archived(msg);
    let key = (chat_id.0, user_id);
    let max_msgs = state.cfg.quotes.max_messages;
    let debounce_ms = state.cfg.quotes.dm_forward_debounce_ms;

    let flush_now_batch: Option<PendingForwardBatch> = match state.dm_forward_batches.entry(key) {
        Entry::Occupied(mut occ) => {
            let entry = occ.get_mut();
            entry.timer.abort();
            entry.items.push(archived);
            entry.last_msg_id = msg.id;
            let should_flush = entry.items.len() >= max_msgs
                || entry.first_seen.elapsed() >= Duration::from_secs(3);
            if should_flush {
                Some(occ.remove())
            } else {
                entry.timer =
                    spawn_dm_flush_timer(bot.clone(), state.clone(), key, chat_id, debounce_ms);
                None
            }
        }
        Entry::Vacant(vac) => {
            if max_msgs <= 1 {
                // Edge case: max_messages == 1 -> flush immediately without timer
                let dummy = state.tasks.spawn(async {}).abort_handle();
                Some(PendingForwardBatch {
                    items: vec![archived],
                    first_seen: Instant::now(),
                    timer: dummy,
                    last_msg_id: msg.id,
                })
            } else {
                let handle =
                    spawn_dm_flush_timer(bot.clone(), state.clone(), key, chat_id, debounce_ms);
                vac.insert(PendingForwardBatch {
                    items: vec![archived],
                    first_seen: Instant::now(),
                    timer: handle,
                    last_msg_id: msg.id,
                });
                None
            }
        }
    };

    if let Some(batch) = flush_now_batch {
        let bot_c = bot;
        let state_c = state.clone();
        state.tasks.spawn(async move {
            render_dm_batch(&bot_c, &state_c, chat_id, batch).await;
        });
    }

    Ok(())
}

fn spawn_dm_flush_timer(
    bot: AppBot,
    state: AppState,
    key: (i64, i64),
    chat_id: ChatId,
    debounce_ms: u64,
) -> AbortHandle {
    let tasks = state.tasks.clone();
    tasks
        .spawn(async move {
            tokio::time::sleep(Duration::from_millis(debounce_ms)).await;
            flush_dm_batch(&bot, &state, key, chat_id).await;
        })
        .abort_handle()
}

async fn flush_dm_batch(bot: &AppBot, state: &AppState, key: (i64, i64), chat_id: ChatId) {
    let Some((_, batch)) = state.dm_forward_batches.remove(&key) else {
        return;
    };
    render_dm_batch(bot, state, chat_id, batch).await;
}

/// Flush every pending DM forwarded quote batch during graceful shutdown before closing PostgreSQL.
pub async fn flush_all_dm_batches(bot: &AppBot, state: &AppState) {
    let keys: Vec<(i64, i64)> = state
        .dm_forward_batches
        .iter()
        .map(|entry| *entry.key())
        .collect();
    if keys.is_empty() {
        return;
    }
    stream::iter(keys)
        .for_each_concurrent(4, |key| async move {
            if let Some((_, batch)) = state.dm_forward_batches.remove(&key) {
                batch.timer.abort();
                render_dm_batch(bot, state, ChatId(key.0), batch).await;
            }
        })
        .await;
}

async fn render_dm_batch(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    batch: PendingForwardBatch,
) {
    if batch.items.is_empty() {
        return;
    }
    let settings =
        quotes::get_or_default_settings(state.db.pool(), chat_id.0, state.cfg.quotes.default_scale)
            .await
            .unwrap_or_else(|_| {
                QuoteSettings::default_for(chat_id.0, state.cfg.quotes.default_scale)
            });

    // In DM forwarding, include media & collapse forwarded albums automatically
    let bubbles = hydrate_bubbles(
        bot,
        state,
        &batch.items,
        HydrateOptions {
            include_reply: settings.include_reply,
            include_media: true,
            text_only: false,
            allow_album_collage: true,
            fetch_albums_from_db: false,
            show_role_badge: false,
            show_topic_badge: false,
            first_quote_override: None,
        },
    )
    .await;

    let style = QuoteBubbleStyle::from_db(&settings.bubble_style);
    let backdrop = QuoteBackdrop::from_db(&settings.backdrop_style);
    let output_format = if settings.output_format.eq_ignore_ascii_case("png") {
        QuoteOutputFormat::PngImage
    } else if settings.output_format.eq_ignore_ascii_case("img")
        || settings.output_format.eq_ignore_ascii_case("image")
    {
        QuoteOutputFormat::BackdropPhoto { backdrop }
    } else {
        QuoteOutputFormat::WebpSticker {
            exact_512_edge: false,
        }
    };

    if let Err(err) = render_and_send_quote(
        bot,
        state,
        chat_id,
        None,
        Some(batch.last_msg_id),
        bubbles,
        settings.scale,
        style,
        output_format,
        false,
        false,
        settings.smart_crop,
    )
    .await
    {
        warn!(error = %err, chat_id = chat_id.0, "failed rendering DM forwarded quote batch");
    }
}

#[allow(clippy::too_many_arguments)]
async fn render_and_send_quote(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<teloxide::types::MessageId>,
    bubbles: Vec<QuoteBubbleInput>,
    scale: f32,
    style: QuoteBubbleStyle,
    output_format: QuoteOutputFormat,
    show_role_badge: bool,
    show_topic_badge: bool,
    smart_crop: bool,
) -> AppResult<()> {
    let twemoji_texts = collect_twemoji_texts(&bubbles);
    let twemoji_map = state
        .assets
        .prefetch_twemojis_for_texts(twemoji_texts)
        .await;

    let started = Instant::now();
    let job = QuoteRenderJob {
        messages: bubbles,
        scale,
        style,
        output_format,
        show_role_badge,
        show_topic_badge,
        smart_crop,
        twemoji_map,
    };

    let rendered = match state.renderer.render(job).await {
        Ok(r) => {
            state
                .metrics
                .quotes_rendered_total
                .fetch_add(1, Ordering::Relaxed);
            state
                .metrics
                .quote_render_ms_sum
                .fetch_add(started.elapsed().as_millis() as u64, Ordering::Relaxed);
            r
        }
        Err(err) => {
            state
                .metrics
                .quotes_failed_total
                .fetch_add(1, Ordering::Relaxed);
            warn!(error = %err, "quote render failed");
            let _ = send_html(
                bot,
                chat_id,
                thread_id,
                reply_to,
                "Не удалось отрендерить цитату. Попробуйте еще раз.",
            )
            .await;
            return Ok(());
        }
    };

    match rendered.format {
        QuoteOutputFormat::PngImage => {
            send_png_document(bot, chat_id, thread_id, reply_to, rendered.bytes).await?;
        }
        QuoteOutputFormat::BackdropPhoto { .. } | QuoteOutputFormat::StoryPhoto { .. } => {
            send_png_photo(bot, chat_id, thread_id, reply_to, rendered.bytes).await?;
        }
        QuoteOutputFormat::WebpSticker { .. } => {
            send_webp_sticker(bot, chat_id, thread_id, reply_to, rendered.bytes).await?;
        }
    }
    Ok(())
}

fn collect_twemoji_texts(bubbles: &[QuoteBubbleInput]) -> Vec<&str> {
    let mut texts: Vec<&str> = Vec::new();
    for b in bubbles {
        texts.push(b.sender_name.as_str());
        texts.push(b.text.as_str());
        if let Some(ref topic) = b.topic_name {
            texts.push(topic.as_str());
        }
        if let Some(ref rep) = b.reply {
            texts.push(rep.snippet.as_str());
        }
        if let Some(ref frag) = b.quoted_fragment {
            texts.push(frag.text.as_str());
        }
        if let Some(ref spec) = b.special {
            match spec {
                QuoteSpecialCard::Poll {
                    question, options, ..
                } => {
                    texts.push(question.as_str());
                    for opt in options {
                        texts.push(opt.text.as_str());
                    }
                }
                QuoteSpecialCard::Service { text } => texts.push(text.as_str()),
                QuoteSpecialCard::Audio {
                    title, performer, ..
                } => {
                    texts.push(title.as_str());
                    if let Some(p) = performer {
                        texts.push(p.as_str());
                    }
                }
                QuoteSpecialCard::Giveaway { title, subtitle } => {
                    texts.push(title.as_str());
                    texts.push(subtitle.as_str());
                }
                QuoteSpecialCard::Location { title, address, .. } => {
                    if let Some(t) = title {
                        texts.push(t.as_str());
                    }
                    if let Some(a) = address {
                        texts.push(a.as_str());
                    }
                }
                QuoteSpecialCard::Story { chat_title } => texts.push(chat_title.as_str()),
                QuoteSpecialCard::Contact { name, .. } => texts.push(name.as_str()),
                QuoteSpecialCard::Document { file_name, .. } => texts.push(file_name.as_str()),
                QuoteSpecialCard::Voice { .. } | QuoteSpecialCard::VideoNote { .. } => {}
            }
        }
    }
    texts
}

/// Handle `/qs [emoji]` — save a replied static sticker, photo, image document, or rendered quote
/// into the group's sticker pack (strictly group administrators, 1:1 with @QuotLyBot).
///
/// Never silently creates a new pack when the 120-sticker Telegram limit is reached: warns the
/// admin, suggests cleaning via `/qd`, and offers explicit confirmation to open pack `#2`, `#3`...
pub async fn handle_quote_save(
    bot: &AppBot,
    state: &AppState,
    msg: &Message,
    args: &str,
) -> AppResult<()> {
    let chat_id = msg.chat.id;
    let thread_id = msg.thread_id;

    if chat_id.0 > 0 {
        send_html(
            bot,
            chat_id,
            thread_id,
            Some(msg.id),
            "Команда <code>/qs</code> работает только в групповых чатах.",
        )
        .await?;
        return Ok(());
    }

    if !is_message_from_chat_admin(bot, msg).await {
        send_html(
            bot,
            chat_id,
            thread_id,
            Some(msg.id),
            "Сохранять стикеры в стикерпак чата могут только администраторы группы.",
        )
        .await?;
        return Ok(());
    }

    let Some(replied) = msg.reply_to_message() else {
        send_html(
            bot,
            chat_id,
            thread_id,
            Some(msg.id),
            "Ответьте командой <code>/qs [эмодзи]</code> на статический стикер, фото, изображение (PNG/JPEG) или обычное сообщение, чтобы сохранить его в стикерпак чата.",
        )
        .await?;
        return Ok(());
    };

    let caller_uid = msg.from.as_ref().map(|u| u.id.0);
    let settings =
        quotes::get_or_default_settings(state.db.pool(), chat_id.0, state.cfg.quotes.default_scale)
            .await?;

    let (webp_bytes, source_emoji) =
        match prepare_sticker_source(bot, state, chat_id, replied, &settings).await {
            Ok(v) => v,
            Err(friendly) => {
                send_html(bot, chat_id, thread_id, Some(msg.id), &friendly).await?;
                return Ok(());
            }
        };

    let emoji_list = extract_emoji_list(args, source_emoji.as_deref(), &settings.sticker_emoji);
    let chat_title = msg.chat.title().unwrap_or("Цитаты чата").to_owned();

    let chat_lock = state
        .pack_locks
        .entry(chat_id.0)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone();
    let _pack_guard = chat_lock.lock().await;

    let active_pack = quotes::get_active_pack(state.db.pool(), chat_id.0).await?;

    if let Some(mut pack) = active_pack {
        if pack.owner_unreachable {
            let next_idx = quotes::next_pack_index(state.db.pool(), chat_id.0).await?;
            let token = store_pending_pack(
                state,
                PendingPackCreation {
                    chat_id: chat_id.0,
                    chat_title,
                    webp_bytes,
                    emoji_list,
                    source_message_id: Some(replied.id.0),
                    custom_title: None,
                },
            );
            drop(_pack_guard);
            send_owner_unreachable_prompt(
                bot,
                chat_id,
                thread_id,
                Some(msg.id),
                &pack,
                next_idx,
                &token,
            )
            .await?;
            return Ok(());
        }

        // Reconcile live Telegram count near or at the 120 limit (self-heals @Stickers deletions)
        if pack.sticker_count >= RECONCILE_STICKER_THRESHOLD {
            match bot.get_sticker_set(&pack.pack_name).await {
                Ok(set) => {
                    let live_count = set.stickers.len() as i32;
                    let _ = quotes::sync_pack_state(
                        state.db.pool(),
                        pack.id,
                        live_count,
                        Some(&set.title),
                    )
                    .await;
                    pack.sticker_count = live_count;
                    pack.pack_title = set.title;
                }
                Err(err) if is_stickerset_invalid(&err.to_string()) => {
                    let _ = quotes::mark_pack_deleted(state.db.pool(), pack.id).await;
                    let next_idx = quotes::next_pack_index(state.db.pool(), chat_id.0).await?;
                    let token = store_pending_pack(
                        state,
                        PendingPackCreation {
                            chat_id: chat_id.0,
                            chat_title,
                            webp_bytes,
                            emoji_list,
                            source_message_id: Some(replied.id.0),
                            custom_title: None,
                        },
                    );
                    drop(_pack_guard);
                    send_deleted_pack_prompt(
                        bot,
                        chat_id,
                        thread_id,
                        Some(msg.id),
                        &pack,
                        next_idx,
                        &token,
                    )
                    .await?;
                    return Ok(());
                }
                Err(err) => {
                    debug!(error = %err, pack_name = %pack.pack_name, "getStickerSet reconcile failed; proceeding");
                }
            }
        }

        if pack.sticker_count >= MAX_REGULAR_STICKERS_PER_PACK {
            let next_idx = quotes::next_pack_index(state.db.pool(), chat_id.0).await?;
            let token = store_pending_pack(
                state,
                PendingPackCreation {
                    chat_id: chat_id.0,
                    chat_title,
                    webp_bytes,
                    emoji_list,
                    source_message_id: Some(replied.id.0),
                    custom_title: None,
                },
            );
            drop(_pack_guard);
            send_pack_full_prompt(
                bot,
                chat_id,
                thread_id,
                Some(msg.id),
                &pack,
                next_idx,
                &token,
            )
            .await?;
            return Ok(());
        }

        let sticker = InputSticker {
            sticker: InputFile::memory(webp_bytes.clone()).file_name("quote.webp"),
            format: StickerFormat::Static,
            emoji_list: emoji_list.clone(),
            mask_position: None,
            keywords: vec![],
        };

        match bot
            .add_sticker_to_set(UserId(pack.owner_user_id as u64), &pack.pack_name, sticker)
            .await
        {
            Ok(_) => {
                let mut live_count = pack.sticker_count + 1;
                if let Ok(set) = bot.get_sticker_set(&pack.pack_name).await {
                    live_count = set.stickers.len() as i32;
                    let _ = quotes::sync_pack_state(
                        state.db.pool(),
                        pack.id,
                        live_count,
                        Some(&set.title),
                    )
                    .await;
                    pack.pack_title = set.title;
                    if let Some(last) = set.stickers.last() {
                        let _ = quotes::record_pack_item(
                            state.db.pool(),
                            pack.id,
                            &last.file.id.0,
                            &last.file.unique_id.0,
                            chat_id.0,
                            Some(replied.id.0),
                            caller_uid.unwrap_or(0) as i64,
                            Some(live_count),
                        )
                        .await;
                    }
                } else {
                    let _ =
                        quotes::sync_pack_state(state.db.pool(), pack.id, live_count, None).await;
                }
                drop(_pack_guard);
                let emoji_preview = emoji_list.join("");
                send_html(
                    bot,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    &format!(
                        "Стикер сохранен в <a href=\"https://t.me/addstickers/{}\">{}</a> ({live_count}/{MAX_REGULAR_STICKERS_PER_PACK}) {}",
                        escape_html(&pack.pack_name),
                        escape_html(&pack.pack_title),
                        escape_html(&emoji_preview),
                    ),
                )
                .await?;
                return Ok(());
            }
            Err(err) => {
                let err_str = err.to_string();
                if is_stickerset_full(&err_str) {
                    let live_count = match bot.get_sticker_set(&pack.pack_name).await {
                        Ok(set) => {
                            let cnt = set.stickers.len() as i32;
                            let _ = quotes::sync_pack_state(
                                state.db.pool(),
                                pack.id,
                                cnt,
                                Some(&set.title),
                            )
                            .await;
                            pack.pack_title = set.title;
                            cnt
                        }
                        Err(_) => MAX_REGULAR_STICKERS_PER_PACK,
                    };
                    pack.sticker_count = live_count.max(MAX_REGULAR_STICKERS_PER_PACK);
                    let next_idx = quotes::next_pack_index(state.db.pool(), chat_id.0).await?;
                    let token = store_pending_pack(
                        state,
                        PendingPackCreation {
                            chat_id: chat_id.0,
                            chat_title,
                            webp_bytes,
                            emoji_list,
                            source_message_id: Some(replied.id.0),
                            custom_title: None,
                        },
                    );
                    drop(_pack_guard);
                    send_pack_full_prompt(
                        bot,
                        chat_id,
                        thread_id,
                        Some(msg.id),
                        &pack,
                        next_idx,
                        &token,
                    )
                    .await?;
                    return Ok(());
                }
                if is_stickerset_invalid(&err_str) || is_owner_unavailable(&err_str) {
                    // Distinguish genuinely deleted set from stale/wrong owner_user_id (e.g. after `/qpack link`)
                    match bot.get_sticker_set(&pack.pack_name).await {
                        Err(e) if is_stickerset_invalid(&e.to_string()) => {
                            let _ = quotes::mark_pack_deleted(state.db.pool(), pack.id).await;
                            let next_idx =
                                quotes::next_pack_index(state.db.pool(), chat_id.0).await?;
                            let token = store_pending_pack(
                                state,
                                PendingPackCreation {
                                    chat_id: chat_id.0,
                                    chat_title,
                                    webp_bytes,
                                    emoji_list,
                                    source_message_id: Some(replied.id.0),
                                    custom_title: None,
                                },
                            );
                            drop(_pack_guard);
                            send_deleted_pack_prompt(
                                bot,
                                chat_id,
                                thread_id,
                                Some(msg.id),
                                &pack,
                                next_idx,
                                &token,
                            )
                            .await?;
                            return Ok(());
                        }
                        _ => {
                            // Pack still exists: try alternate admin/owner candidates to self-heal owner_user_id
                            let alt_owners = resolve_alternate_pack_owners(
                                bot,
                                chat_id,
                                caller_uid,
                                state.cfg.telegram.owner_user_id,
                                pack.owner_user_id,
                            )
                            .await;
                            for alt_uid in alt_owners {
                                let retry_sticker = InputSticker {
                                    sticker: InputFile::memory(webp_bytes.clone())
                                        .file_name("quote.webp"),
                                    format: StickerFormat::Static,
                                    emoji_list: emoji_list.clone(),
                                    mask_position: None,
                                    keywords: vec![],
                                };
                                if bot
                                    .add_sticker_to_set(
                                        UserId(alt_uid as u64),
                                        &pack.pack_name,
                                        retry_sticker,
                                    )
                                    .await
                                    .is_ok()
                                {
                                    let _ = quotes::update_pack_owner(
                                        state.db.pool(),
                                        pack.id,
                                        alt_uid,
                                    )
                                    .await;
                                    let mut live_count = pack.sticker_count + 1;
                                    if let Ok(set) = bot.get_sticker_set(&pack.pack_name).await {
                                        live_count = set.stickers.len() as i32;
                                        let _ = quotes::sync_pack_state(
                                            state.db.pool(),
                                            pack.id,
                                            live_count,
                                            Some(&set.title),
                                        )
                                        .await;
                                        pack.pack_title = set.title;
                                        if let Some(last) = set.stickers.last() {
                                            let _ = quotes::record_pack_item(
                                                state.db.pool(),
                                                pack.id,
                                                &last.file.id.0,
                                                &last.file.unique_id.0,
                                                chat_id.0,
                                                Some(replied.id.0),
                                                caller_uid.unwrap_or(0) as i64,
                                                Some(live_count),
                                            )
                                            .await;
                                        }
                                    } else {
                                        let _ = quotes::sync_pack_state(
                                            state.db.pool(),
                                            pack.id,
                                            live_count,
                                            None,
                                        )
                                        .await;
                                    }
                                    drop(_pack_guard);
                                    let emoji_preview = emoji_list.join("");
                                    send_html(
                                        bot,
                                        chat_id,
                                        thread_id,
                                        Some(msg.id),
                                        &format!(
                                            "Стикер сохранен в <a href=\"https://t.me/addstickers/{}\">{}</a> ({live_count}/{MAX_REGULAR_STICKERS_PER_PACK}) {}",
                                            escape_html(&pack.pack_name),
                                            escape_html(&pack.pack_title),
                                            escape_html(&emoji_preview),
                                        ),
                                    )
                                    .await?;
                                    return Ok(());
                                }
                            }

                            let _ =
                                quotes::mark_pack_owner_unreachable(state.db.pool(), pack.id).await;
                            let next_idx =
                                quotes::next_pack_index(state.db.pool(), chat_id.0).await?;
                            let token = store_pending_pack(
                                state,
                                PendingPackCreation {
                                    chat_id: chat_id.0,
                                    chat_title,
                                    webp_bytes,
                                    emoji_list,
                                    source_message_id: Some(replied.id.0),
                                    custom_title: None,
                                },
                            );
                            drop(_pack_guard);
                            send_owner_unreachable_prompt(
                                bot,
                                chat_id,
                                thread_id,
                                Some(msg.id),
                                &pack,
                                next_idx,
                                &token,
                            )
                            .await?;
                            return Ok(());
                        }
                    }
                }
                warn!(error = %err_str, chat_id = chat_id.0, pack_name = %pack.pack_name, "addStickerToSet failed");
                drop(_pack_guard);
                send_html(
                    bot,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    "Не удалось добавить стикер в пак. Попробуйте еще раз позже.",
                )
                .await?;
                return Ok(());
            }
        }
    }

    // No active pack yet -> create the first (or next) pack owned by the invoking admin
    let created = create_next_pack_locked(
        bot,
        state,
        chat_id,
        &chat_title,
        None,
        caller_uid,
        &webp_bytes,
        &emoji_list,
        Some(replied.id.0),
    )
    .await;

    match created {
        Ok(pack) => {
            drop(_pack_guard);
            let emoji_preview = emoji_list.join("");
            send_html(
                bot,
                chat_id,
                thread_id,
                Some(msg.id),
                &format!(
                    "Создан стикерпак чата <a href=\"https://t.me/addstickers/{}\">{}</a> ({}/{MAX_REGULAR_STICKERS_PER_PACK}) {}",
                    escape_html(&pack.pack_name),
                    escape_html(&pack.pack_title),
                    pack.sticker_count,
                    escape_html(&emoji_preview),
                ),
            )
            .await?;
        }
        Err(PackCreateError::AnonymousNeedsButton) => {
            let next_idx = quotes::next_pack_index(state.db.pool(), chat_id.0).await?;
            let token = store_pending_pack(
                state,
                PendingPackCreation {
                    chat_id: chat_id.0,
                    chat_title,
                    webp_bytes,
                    emoji_list,
                    source_message_id: Some(replied.id.0),
                    custom_title: None,
                },
            );
            drop(_pack_guard);
            let kb = InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::callback(
                format!("➕ Создать стикерпак #{next_idx} от моего имени"),
                format!("qpack:new:{token}"),
            )]]);
            let html = format!(
                "Telegram не позволяет назначить анонимного администратора владельцем стикерпака.\n\
                 Нажмите /start в ЛС с @{} и подтвердите создание кнопкой ниже (она передаст ваш личный ID).",
                escape_html(&state.bot_username),
            );
            send_html_with_kb(bot, chat_id, thread_id, Some(msg.id), &html, kb).await?;
        }
        Err(PackCreateError::NeedsPrivateStart) => {
            drop(_pack_guard);
            send_html(
                bot,
                chat_id,
                thread_id,
                Some(msg.id),
                &format!(
                    "Чтобы создать стикерпак группы, сначала откройте личный чат с @{} и нажмите /start (требование Telegram), затем повторите <code>/qs</code>.",
                    escape_html(&state.bot_username)
                ),
            )
            .await?;
        }
        Err(PackCreateError::Upstream(err_text)) => {
            warn!(error = %err_text, chat_id = chat_id.0, "createNewStickerSet failed");
            drop(_pack_guard);
            send_html(
                bot,
                chat_id,
                thread_id,
                Some(msg.id),
                "Не удалось создать стикерпак чата. Попробуйте еще раз позже.",
            )
            .await?;
        }
    }

    Ok(())
}

/// Handle `/qd` — delete replied sticker from ANY stickerpack owned by this chat (admin only).
pub async fn handle_quote_delete(bot: &AppBot, state: &AppState, msg: &Message) -> AppResult<()> {
    let chat_id = msg.chat.id;
    let thread_id = msg.thread_id;

    if chat_id.0 > 0 {
        send_html(
            bot,
            chat_id,
            thread_id,
            Some(msg.id),
            "Команда <code>/qd</code> работает только в групповых чатах.",
        )
        .await?;
        return Ok(());
    }

    if !is_message_from_chat_admin(bot, msg).await {
        send_html(
            bot,
            chat_id,
            thread_id,
            Some(msg.id),
            "Удалять стикеры из пака чата могут только администраторы.",
        )
        .await?;
        return Ok(());
    }

    let Some(sticker) = msg.reply_to_message().and_then(|m| m.sticker()) else {
        send_html(
            bot,
            chat_id,
            thread_id,
            Some(msg.id),
            "Ответьте командой <code>/qd</code> на стикер из стикерпака этого чата.",
        )
        .await?;
        return Ok(());
    };

    let Some(set_name) = sticker.set_name.as_deref() else {
        send_html(
            bot,
            chat_id,
            thread_id,
            Some(msg.id),
            "Этот стикер не принадлежит стикерпаку чата.",
        )
        .await?;
        return Ok(());
    };

    let chat_lock = state
        .pack_locks
        .entry(chat_id.0)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone();
    let _pack_guard = chat_lock.lock().await;

    let Some(pack) = quotes::get_pack_by_name(state.db.pool(), chat_id.0, set_name).await? else {
        drop(_pack_guard);
        send_html(
            bot,
            chat_id,
            thread_id,
            Some(msg.id),
            "Этот стикер не относится к стикерпакам этого чата.",
        )
        .await?;
        return Ok(());
    };

    match bot.delete_sticker_from_set(sticker.file.id.0.clone()).await {
        Ok(_) => {}
        Err(err) => {
            let err_str = err.to_string();
            if is_sticker_not_found(&err_str) {
                let exact_cnt = bot
                    .get_sticker_set(&pack.pack_name)
                    .await
                    .ok()
                    .map(|s| s.stickers.len() as i32);
                let _ = quotes::remove_pack_item(
                    state.db.pool(),
                    pack.id,
                    &sticker.file.unique_id.0,
                    exact_cnt,
                )
                .await;
                if exact_cnt.is_none() && is_stickerset_invalid(&err_str) {
                    let _ = quotes::mark_pack_deleted(state.db.pool(), pack.id).await;
                }
                drop(_pack_guard);
                send_html(
                    bot,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    "Этот стикер уже удален из стикерпака чата.",
                )
                .await?;
                return Ok(());
            }
            warn!(error = %err_str, chat_id = chat_id.0, pack_name = %pack.pack_name, "deleteStickerFromSet failed");
            drop(_pack_guard);
            send_html(
                bot,
                chat_id,
                thread_id,
                Some(msg.id),
                "Не удалось удалить стикер из пака. Попробуйте еще раз позже.",
            )
            .await?;
            return Ok(());
        }
    }

    let reply_text = match bot.get_sticker_set(&pack.pack_name).await {
        Ok(set) => {
            let live_count = set.stickers.len() as i32;
            let _ = quotes::remove_pack_item(
                state.db.pool(),
                pack.id,
                &sticker.file.unique_id.0,
                Some(live_count),
            )
            .await;
            let _ = quotes::sync_pack_state(state.db.pool(), pack.id, live_count, Some(&set.title))
                .await;
            format!(
                "Стикер удален из <a href=\"https://t.me/addstickers/{}\">{}</a> ({live_count}/{MAX_REGULAR_STICKERS_PER_PACK}). 🗑",
                escape_html(&pack.pack_name),
                escape_html(&set.title),
            )
        }
        Err(err) if is_stickerset_invalid(&err.to_string()) => {
            // Deleting the last sticker deletes the whole set in Telegram
            let _ = quotes::remove_pack_item(
                state.db.pool(),
                pack.id,
                &sticker.file.unique_id.0,
                Some(0),
            )
            .await;
            let _ = quotes::mark_pack_deleted(state.db.pool(), pack.id).await;
            format!(
                "Удален последний стикер из «{}» — Telegram автоматически удалил пустой пак. Следующий <code>/qs</code> создаст новый. 🗑",
                escape_html(&pack.pack_title),
            )
        }
        Err(_) => {
            let _ =
                quotes::remove_pack_item(state.db.pool(), pack.id, &sticker.file.unique_id.0, None)
                    .await;
            "Стикер удален из стикерпака чата. 🗑".to_owned()
        }
    };

    drop(_pack_guard);
    send_html(bot, chat_id, thread_id, Some(msg.id), &reply_text).await?;
    Ok(())
}

/// Handle `/qpos <n>` — move the replied sticker to 1-based position `n` in its chat stickerpack
/// (admin only, 1:1 with @QuotLyBot).
pub async fn handle_quote_position(
    bot: &AppBot,
    state: &AppState,
    msg: &Message,
    args: &str,
) -> AppResult<()> {
    let chat_id = msg.chat.id;
    let thread_id = msg.thread_id;

    if chat_id.0 > 0 {
        send_html(
            bot,
            chat_id,
            thread_id,
            Some(msg.id),
            "Команда <code>/qpos</code> работает только в групповых чатах.",
        )
        .await?;
        return Ok(());
    }

    if !is_message_from_chat_admin(bot, msg).await {
        send_html(
            bot,
            chat_id,
            thread_id,
            Some(msg.id),
            "Менять порядок стикеров в паке чата могут только администраторы.",
        )
        .await?;
        return Ok(());
    }

    let pos: u32 = match args.split_whitespace().next().and_then(|s| s.parse().ok()) {
        Some(n) if (1..=MAX_REGULAR_STICKERS_PER_PACK as u32).contains(&n) => n,
        _ => {
            send_html(
                bot,
                chat_id,
                thread_id,
                Some(msg.id),
                "Ответьте на стикер из пака чата и укажите новую позицию от 1 до 120, например: <code>/qpos 1</code>",
            )
            .await?;
            return Ok(());
        }
    };

    let Some(sticker) = msg.reply_to_message().and_then(|m| m.sticker()) else {
        send_html(
            bot,
            chat_id,
            thread_id,
            Some(msg.id),
            "Ответьте командой <code>/qpos &lt;номер&gt;</code> на стикер из стикерпака этого чата.",
        )
        .await?;
        return Ok(());
    };

    let Some(set_name) = sticker.set_name.as_deref() else {
        send_html(
            bot,
            chat_id,
            thread_id,
            Some(msg.id),
            "Этот стикер не принадлежит стикерпаку чата.",
        )
        .await?;
        return Ok(());
    };

    let Some(pack) = quotes::get_pack_by_name(state.db.pool(), chat_id.0, set_name).await? else {
        send_html(
            bot,
            chat_id,
            thread_id,
            Some(msg.id),
            "Этот стикер не относится к стикерпакам этого чата.",
        )
        .await?;
        return Ok(());
    };

    match bot
        .set_sticker_position_in_set(sticker.file.id.0.clone(), pos - 1)
        .await
    {
        Ok(_) => {
            send_html(
                bot,
                chat_id,
                thread_id,
                Some(msg.id),
                &format!(
                    "Стикер перемещен на позицию {pos} в <a href=\"https://t.me/addstickers/{}\">{}</a> 📌",
                    escape_html(&pack.pack_name),
                    escape_html(&pack.pack_title),
                ),
            )
            .await?;
        }
        Err(err) => {
            warn!(error = %err, chat_id = chat_id.0, pack_name = %pack.pack_name, "setStickerPositionInSet failed");
            send_html(
                bot,
                chat_id,
                thread_id,
                Some(msg.id),
                "Не удалось переместить стикер. Убедитесь, что стикер еще есть в паке.",
            )
            .await?;
        }
    }

    Ok(())
}

/// Handle `/qpack` — list, rename, switch active pack, or explicitly create a new pack volume
/// (strictly group administrators).
pub async fn handle_quote_pack_command(
    bot: &AppBot,
    state: &AppState,
    msg: &Message,
    args: &str,
) -> AppResult<()> {
    let chat_id = msg.chat.id;
    let thread_id = msg.thread_id;

    if chat_id.0 > 0 {
        send_html(
            bot,
            chat_id,
            thread_id,
            Some(msg.id),
            "Управление стикерпаками работает только в групповых чатах.",
        )
        .await?;
        return Ok(());
    }

    if !is_message_from_chat_admin(bot, msg).await {
        send_html(
            bot,
            chat_id,
            thread_id,
            Some(msg.id),
            "Управлять стикерпаками чата могут только администраторы группы.",
        )
        .await?;
        return Ok(());
    }

    let trimmed = args.trim();
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let sub = parts.next().unwrap_or("").to_lowercase();
    let rest = parts.next().unwrap_or("").trim();

    match sub.as_str() {
        "" | "list" => {
            let mut packs = quotes::list_chat_packs(state.db.pool(), chat_id.0).await?;
            // Refresh active pack live count & title best-effort
            if let Some(active) = packs.iter_mut().find(|p| p.is_active)
                && let Ok(set) = bot.get_sticker_set(&active.pack_name).await
            {
                let live_count = set.stickers.len() as i32;
                let _ = quotes::sync_pack_state(
                    state.db.pool(),
                    active.id,
                    live_count,
                    Some(&set.title),
                )
                .await;
                active.sticker_count = live_count;
                active.pack_title = set.title;
            }
            let (html, kb) = render_qpack_list_ui(chat_id.0, &packs);
            if let Some(markup) = kb {
                send_html_with_kb(bot, chat_id, thread_id, Some(msg.id), &html, markup).await?;
            } else {
                send_html(bot, chat_id, thread_id, Some(msg.id), &html).await?;
            }
        }
        "rename" | "title" => {
            let (explicit_index, raw_title) = parse_rename_args(rest);
            let new_title = match sanitize_custom_pack_title(raw_title) {
                Ok(t) => t,
                Err(hint) => {
                    send_html(
                        bot,
                        chat_id,
                        thread_id,
                        Some(msg.id),
                        &format!(
                            "{hint}\nПримеры:\n<code>/qpack rename Цитаты нашей группы</code>\n<code>/qpack rename #2 Золотой фонд</code>"
                        ),
                    )
                    .await?;
                    return Ok(());
                }
            };

            let chat_lock = state
                .pack_locks
                .entry(chat_id.0)
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone();
            let _pack_guard = chat_lock.lock().await;

            let target_pack = if let Some(idx) = explicit_index {
                quotes::get_pack_by_index(state.db.pool(), chat_id.0, idx).await?
            } else if let Some(set_name) = msg
                .reply_to_message()
                .and_then(|r| r.sticker())
                .and_then(|s| s.set_name.as_deref())
            {
                quotes::get_pack_by_name(state.db.pool(), chat_id.0, set_name).await?
            } else {
                match quotes::get_active_pack(state.db.pool(), chat_id.0).await? {
                    Some(p) => Some(p),
                    None => quotes::list_chat_packs(state.db.pool(), chat_id.0)
                        .await?
                        .into_iter()
                        .last(),
                }
            };

            let Some(pack) = target_pack else {
                drop(_pack_guard);
                send_html(
                    bot,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    "Подходящий стикерпак чата не найден. Список паков: <code>/qpack</code>",
                )
                .await?;
                return Ok(());
            };

            match bot.set_sticker_set_title(&pack.pack_name, &new_title).await {
                Ok(_) => {
                    quotes::rename_pack(state.db.pool(), pack.id, &new_title).await?;
                    drop(_pack_guard);
                    send_html(
                        bot,
                        chat_id,
                        thread_id,
                        Some(msg.id),
                        &format!(
                            "Стикерпак #{} переименован в <a href=\"https://t.me/addstickers/{}\">{}</a> ✏️",
                            pack.pack_index,
                            escape_html(&pack.pack_name),
                            escape_html(&new_title),
                        ),
                    )
                    .await?;
                }
                Err(err) => {
                    let err_str = err.to_string();
                    if is_stickerset_invalid(&err_str) {
                        let _ = quotes::mark_pack_deleted(state.db.pool(), pack.id).await;
                        drop(_pack_guard);
                        send_html(
                            bot,
                            chat_id,
                            thread_id,
                            Some(msg.id),
                            "Этот стикерпак был удален в Telegram и больше недоступен.",
                        )
                        .await?;
                    } else if is_title_invalid(&err_str) {
                        drop(_pack_guard);
                        send_html(
                            bot,
                            chat_id,
                            thread_id,
                            Some(msg.id),
                            "Telegram отклонил это название. Используйте обычный текст длиной от 1 до 64 символов.",
                        )
                        .await?;
                    } else {
                        warn!(error = %err_str, chat_id = chat_id.0, pack_name = %pack.pack_name, "setStickerSetTitle failed");
                        drop(_pack_guard);
                        send_html(
                            bot,
                            chat_id,
                            thread_id,
                            Some(msg.id),
                            "Не удалось переименовать стикерпак. Попробуйте еще раз позже.",
                        )
                        .await?;
                    }
                }
            }
        }
        "use" | "select" => {
            let idx_str = rest.split_whitespace().next().unwrap_or("");
            let idx = idx_str
                .strip_prefix('#')
                .unwrap_or(idx_str)
                .parse::<i32>()
                .ok();
            let Some(pack_index) = idx.filter(|&n| n > 0) else {
                send_html(
                    bot,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    "Укажите номер пака из списка <code>/qpack</code>, например: <code>/qpack use 1</code>",
                )
                .await?;
                return Ok(());
            };

            let chat_lock = state
                .pack_locks
                .entry(chat_id.0)
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone();
            let _pack_guard = chat_lock.lock().await;

            let Some(mut pack) =
                quotes::get_pack_by_index(state.db.pool(), chat_id.0, pack_index).await?
            else {
                drop(_pack_guard);
                send_html(
                    bot,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    "Стикерпак с таким номером не найден. Посмотрите список через <code>/qpack</code>.",
                )
                .await?;
                return Ok(());
            };

            match bot.get_sticker_set(&pack.pack_name).await {
                Ok(set) => {
                    let live_count = set.stickers.len() as i32;
                    let _ = quotes::sync_pack_state(
                        state.db.pool(),
                        pack.id,
                        live_count,
                        Some(&set.title),
                    )
                    .await;
                    pack.sticker_count = live_count;
                    pack.pack_title = set.title;
                }
                Err(err) if is_stickerset_invalid(&err.to_string()) => {
                    let _ = quotes::mark_pack_deleted(state.db.pool(), pack.id).await;
                    drop(_pack_guard);
                    send_html(
                        bot,
                        chat_id,
                        thread_id,
                        Some(msg.id),
                        "Этот стикерпак уже удален в Telegram.",
                    )
                    .await?;
                    return Ok(());
                }
                Err(_) => {}
            }

            quotes::set_active_pack(state.db.pool(), chat_id.0, pack.id).await?;
            drop(_pack_guard);

            let full_note = if pack.sticker_count >= MAX_REGULAR_STICKERS_PER_PACK {
                "\n⚠️ Пак сейчас заполнен (120/120): сначала освободите место через <code>/qd</code>."
            } else {
                ""
            };
            send_html(
                bot,
                chat_id,
                thread_id,
                Some(msg.id),
                &format!(
                    "Активным выбран стикерпак #{}: <a href=\"https://t.me/addstickers/{}\">{}</a> ({}/{MAX_REGULAR_STICKERS_PER_PACK}).{full_note}",
                    pack.pack_index,
                    escape_html(&pack.pack_name),
                    escape_html(&pack.pack_title),
                    pack.sticker_count,
                ),
            )
            .await?;
        }
        "new" | "create" => {
            let custom_title = if rest.is_empty() {
                None
            } else {
                match sanitize_custom_pack_title(rest) {
                    Ok(t) => Some(t),
                    Err(hint) => {
                        send_html(bot, chat_id, thread_id, Some(msg.id), &hint).await?;
                        return Ok(());
                    }
                }
            };

            let Some(replied) = msg.reply_to_message() else {
                send_html(
                    bot,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    "Telegram не разрешает создавать пустой стикерпак.\n\
                     Ответьте командой <code>/qpack new [название]</code> на первый стикер, фото или сообщение, либо нажмите кнопку создания нового пака под предупреждением о лимите 120/120.",
                )
                .await?;
                return Ok(());
            };

            let caller_uid = msg.from.as_ref().map(|u| u.id.0);
            let settings = quotes::get_or_default_settings(
                state.db.pool(),
                chat_id.0,
                state.cfg.quotes.default_scale,
            )
            .await?;

            let (webp_bytes, source_emoji) =
                match prepare_sticker_source(bot, state, chat_id, replied, &settings).await {
                    Ok(v) => v,
                    Err(friendly) => {
                        send_html(bot, chat_id, thread_id, Some(msg.id), &friendly).await?;
                        return Ok(());
                    }
                };
            let emoji_list =
                extract_emoji_list("", source_emoji.as_deref(), &settings.sticker_emoji);
            let chat_title = msg.chat.title().unwrap_or("Цитаты чата").to_owned();

            let chat_lock = state
                .pack_locks
                .entry(chat_id.0)
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone();
            let _pack_guard = chat_lock.lock().await;

            match create_next_pack_locked(
                bot,
                state,
                chat_id,
                &chat_title,
                custom_title.as_deref(),
                caller_uid,
                &webp_bytes,
                &emoji_list,
                Some(replied.id.0),
            )
            .await
            {
                Ok(pack) => {
                    drop(_pack_guard);
                    send_html(
                        bot,
                        chat_id,
                        thread_id,
                        Some(msg.id),
                        &format!(
                            "Создан новый стикерпак #{}: <a href=\"https://t.me/addstickers/{}\">{}</a> ({}/{MAX_REGULAR_STICKERS_PER_PACK}) ✨",
                            pack.pack_index,
                            escape_html(&pack.pack_name),
                            escape_html(&pack.pack_title),
                            pack.sticker_count,
                        ),
                    )
                    .await?;
                }
                Err(PackCreateError::AnonymousNeedsButton) => {
                    let next_idx = quotes::next_pack_index(state.db.pool(), chat_id.0).await?;
                    let token = store_pending_pack(
                        state,
                        PendingPackCreation {
                            chat_id: chat_id.0,
                            chat_title,
                            webp_bytes,
                            emoji_list,
                            source_message_id: Some(replied.id.0),
                            custom_title,
                        },
                    );
                    drop(_pack_guard);
                    let kb = InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::callback(
                        format!("➕ Создать стикерпак #{next_idx} от моего имени"),
                        format!("qpack:new:{token}"),
                    )]]);
                    let html = format!(
                        "Telegram не позволяет назначить анонимного администратора владельцем стикерпака.\n\
                         Нажмите /start в ЛС с @{} и подтвердите создание кнопкой ниже.",
                        escape_html(&state.bot_username),
                    );
                    send_html_with_kb(bot, chat_id, thread_id, Some(msg.id), &html, kb).await?;
                }
                Err(PackCreateError::NeedsPrivateStart) => {
                    drop(_pack_guard);
                    send_html(
                        bot,
                        chat_id,
                        thread_id,
                        Some(msg.id),
                        &format!(
                            "Сначала откройте ЛС с @{} и нажмите /start (требование Telegram), затем повторите <code>/qpack new</code>.",
                            escape_html(&state.bot_username),
                        ),
                    )
                    .await?;
                }
                Err(PackCreateError::Upstream(err_text)) => {
                    warn!(error = %err_text, chat_id = chat_id.0, "/qpack new failed");
                    drop(_pack_guard);
                    send_html(
                        bot,
                        chat_id,
                        thread_id,
                        Some(msg.id),
                        "Не удалось создать новый стикерпак. Попробуйте еще раз позже.",
                    )
                    .await?;
                }
            }
        }
        "link" | "attach" => {
            let pack_name = parse_pack_name_arg(rest).or_else(|| {
                msg.reply_to_message()
                    .and_then(|r| r.sticker())
                    .and_then(|s| s.set_name.clone())
            });
            let Some(pack_name) = pack_name else {
                send_html(
                    bot,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    "Укажите ссылку или короткое имя стикерпака (например <code>/qpack link https://t.me/addstickers/имя_пака</code>) либо ответьте <code>/qpack link</code> на любой стикер из нужного пака.",
                )
                .await?;
                return Ok(());
            };

            let set = match bot.get_sticker_set(&pack_name).await {
                Ok(s) => s,
                Err(_) => {
                    send_html(
                        bot,
                        chat_id,
                        thread_id,
                        Some(msg.id),
                        &format!(
                            "Не удалось найти стикерпак <code>{}</code> в Telegram. Проверьте ссылку или короткое имя.",
                            escape_html(&pack_name),
                        ),
                    )
                    .await?;
                    return Ok(());
                }
            };

            let bot_suffix = format!("_by_{}", state.bot_username).to_lowercase();
            let owned_by_this_bot = set.name.to_lowercase().ends_with(&bot_suffix);
            let chat_title = msg.chat.title().unwrap_or("Цитаты чата").to_owned();

            if owned_by_this_bot {
                let caller_uid = msg.from.as_ref().map(|u| u.id.0);
                let owners = resolve_new_pack_owners(
                    bot,
                    chat_id,
                    caller_uid,
                    state.cfg.telegram.owner_user_id,
                )
                .await;
                let owner_uid = owners.first().copied().unwrap_or(0);

                let chat_lock = state
                    .pack_locks
                    .entry(chat_id.0)
                    .or_insert_with(|| Arc::new(Mutex::new(())))
                    .clone();
                let _pack_guard = chat_lock.lock().await;

                let outcome = quotes::link_existing_pack(
                    state.db.pool(),
                    chat_id.0,
                    owner_uid,
                    &set.name,
                    &set.title,
                    set.stickers.len() as i32,
                )
                .await?;
                drop(_pack_guard);

                match outcome {
                    LinkPackOutcome::Linked(pack) => {
                        send_html(
                            bot,
                            chat_id,
                            thread_id,
                            Some(msg.id),
                            &format!(
                                "Стикерпак <a href=\"https://t.me/addstickers/{}\">{}</a> привязан к чату как <b>#{}</b> ({}/{MAX_REGULAR_STICKERS_PER_PACK}) и выбран активным.\n\
                                 Новые команды <code>/qs</code> будут сохраняться в него.",
                                escape_html(&pack.pack_name),
                                escape_html(&pack.pack_title),
                                pack.pack_index,
                                pack.sticker_count,
                            ),
                        )
                        .await?;
                    }
                    LinkPackOutcome::Reactivated(pack) => {
                        send_html(
                            bot,
                            chat_id,
                            thread_id,
                            Some(msg.id),
                            &format!(
                                "Стикерпак <a href=\"https://t.me/addstickers/{}\">{}</a> (#{}, {}/{MAX_REGULAR_STICKERS_PER_PACK}) снова выбран активным для этого чата.",
                                escape_html(&pack.pack_name),
                                escape_html(&pack.pack_title),
                                pack.pack_index,
                                pack.sticker_count,
                            ),
                        )
                        .await?;
                    }
                    LinkPackOutcome::BoundToAnotherChat => {
                        let token = store_pending_import(
                            state,
                            PendingPackImport {
                                chat_id: chat_id.0,
                                chat_title,
                                source_pack_name: set.name.clone(),
                                source_pack_title: set.title.clone(),
                            },
                        );
                        let static_cnt = set
                            .stickers
                            .iter()
                            .filter(|s| !s.is_animated() && !s.is_video())
                            .count()
                            .min(MAX_REGULAR_STICKERS_PER_PACK as usize);
                        let html = format!(
                            "Стикерпак <a href=\"https://t.me/addstickers/{}\">{}</a> уже привязан к другому чату.\n\
                             Чтобы перенести его стикеры в отдельный пак этой группы, нажмите кнопку ниже или используйте <code>/qpack import {}</code>.",
                            escape_html(&set.name),
                            escape_html(&set.title),
                            escape_html(&set.name),
                        );
                        if static_cnt > 0 {
                            let kb = InlineKeyboardMarkup::new(vec![vec![
                                InlineKeyboardButton::callback(
                                    format!("📥 Импортировать {static_cnt} стик. в пак чата"),
                                    format!("qpack:import:{token}"),
                                ),
                            ]]);
                            send_html_with_kb(bot, chat_id, thread_id, Some(msg.id), &html, kb)
                                .await?;
                        } else {
                            send_html(bot, chat_id, thread_id, Some(msg.id), &html).await?;
                        }
                    }
                }
            } else {
                let static_cnt = set
                    .stickers
                    .iter()
                    .filter(|s| !s.is_animated() && !s.is_video())
                    .count();
                let import_cnt = static_cnt.min(MAX_REGULAR_STICKERS_PER_PACK as usize);
                if import_cnt == 0 {
                    send_html(
                        bot,
                        chat_id,
                        thread_id,
                        Some(msg.id),
                        &format!(
                            "Telegram Bot API запрещает ботам добавлять стикеры в чужие паки (созданные @Stickers, @QuotLyBot или другим ботом).\n\
                             Пак <a href=\"https://t.me/addstickers/{}\">{}</a> состоит только из анимированных или видео-стикеров, поэтому импортировать его в статический стикерпак цитат нельзя.",
                            escape_html(&set.name),
                            escape_html(&set.title),
                        ),
                    )
                    .await?;
                    return Ok(());
                }

                let skipped_note = if static_cnt < set.stickers.len() {
                    format!(
                        " (анимированные и видео-стикеры будут пропущены: {} шт.)",
                        set.stickers.len() - static_cnt
                    )
                } else {
                    String::new()
                };
                let token = store_pending_import(
                    state,
                    PendingPackImport {
                        chat_id: chat_id.0,
                        chat_title,
                        source_pack_name: set.name.clone(),
                        source_pack_title: set.title.clone(),
                    },
                );
                let html = format!(
                    "Telegram Bot API разрешает добавлять стикеры только в паки, созданные этим ботом (оканчиваются на <code>_by_{}</code>).\n\
                     Напрямую пополнять <a href=\"https://t.me/addstickers/{}\">{}</a> нельзя, но можно скопировать в новый привязанный пак чата <b>{import_cnt}</b> статических стикеров с сохранением названия, порядка и эмодзи{skipped_note}.\n\n\
                     После импорта все новые <code>/qs</code> будут добавляться сразу в него.",
                    escape_html(&state.bot_username),
                    escape_html(&set.name),
                    escape_html(&set.title),
                );
                let kb = InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::callback(
                    format!("📥 Импортировать {import_cnt} стик. в пак чата"),
                    format!("qpack:import:{token}"),
                )]]);
                send_html_with_kb(bot, chat_id, thread_id, Some(msg.id), &html, kb).await?;
            }
        }
        "import" | "clone" => {
            let pack_name = parse_pack_name_arg(rest).or_else(|| {
                msg.reply_to_message()
                    .and_then(|r| r.sticker())
                    .and_then(|s| s.set_name.clone())
            });
            let Some(pack_name) = pack_name else {
                send_html(
                    bot,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    "Укажите ссылку или короткое имя пака для импорта (например <code>/qpack import https://t.me/addstickers/имя_пака</code>) либо ответьте <code>/qpack import</code> на стикер.",
                )
                .await?;
                return Ok(());
            };

            let status_msg = send_html_returning(
                bot,
                chat_id,
                thread_id,
                Some(msg.id),
                &format!(
                    "⏳ Импортирую стикерпак <code>{}</code> в новый пак чата. Это может занять до 30 секунд...",
                    escape_html(&pack_name),
                ),
            )
            .await?;

            let caller_uid = msg.from.as_ref().map(|u| u.id.0);
            let chat_title = msg.chat.title().unwrap_or("Цитаты чата").to_owned();
            let chat_lock = state
                .pack_locks
                .entry(chat_id.0)
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone();
            let _pack_guard = chat_lock.lock().await;

            let res = import_external_pack_locked(
                bot,
                state,
                chat_id,
                &chat_title,
                &pack_name,
                caller_uid,
            )
            .await;
            drop(_pack_guard);

            match res {
                Ok(report) => {
                    let done_html = format_import_success_html(&report);
                    let _ = bot
                        .edit_message_text(chat_id, status_msg.id, done_html)
                        .parse_mode(ParseMode::Html)
                        .await;
                }
                Err(PackImportError::AnonymousNeedsButton {
                    source_pack_name,
                    source_pack_title,
                }) => {
                    let token = store_pending_import(
                        state,
                        PendingPackImport {
                            chat_id: chat_id.0,
                            chat_title,
                            source_pack_name,
                            source_pack_title,
                        },
                    );
                    let kb = InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::callback(
                        "📥 Подтвердить импорт от моего имени",
                        format!("qpack:import:{token}"),
                    )]]);
                    let html = format!(
                        "Telegram не позволяет назначить анонимного администратора владельцем нового пака.\n\
                         Нажмите /start в ЛС с @{} и подтвердите импорт кнопкой ниже.",
                        escape_html(&state.bot_username),
                    );
                    let _ = bot
                        .edit_message_text(chat_id, status_msg.id, html)
                        .parse_mode(ParseMode::Html)
                        .reply_markup(kb)
                        .await;
                }
                Err(PackImportError::NeedsPrivateStart) => {
                    let html = format!(
                        "Чтобы создать импортированный стикерпак, сначала откройте ЛС с @{} и нажмите /start (требование Telegram), затем повторите <code>/qpack import {}</code>.",
                        escape_html(&state.bot_username),
                        escape_html(&pack_name),
                    );
                    let _ = bot
                        .edit_message_text(chat_id, status_msg.id, html)
                        .parse_mode(ParseMode::Html)
                        .await;
                }
                Err(PackImportError::Friendly(reason)) => {
                    let _ = bot
                        .edit_message_text(chat_id, status_msg.id, reason)
                        .parse_mode(ParseMode::Html)
                        .await;
                }
            }
        }
        _ => {
            send_html(
                bot,
                chat_id,
                thread_id,
                Some(msg.id),
                "<b>Управление стикерпаками чата</b>\n\
                 • <code>/qpack</code>: список всех стикерпаков чата\n\
                 • <code>/qpack link &lt;ссылка_или_имя&gt;</code>: привязать существующий пак (или ответом на стикер)\n\
                 • <code>/qpack import &lt;ссылка_или_имя&gt;</code>: скопировать чужой пак в новый привязанный пак чата\n\
                 • <code>/qpack rename &lt;название&gt;</code>: переименовать активный пак (или ответом на стикер)\n\
                 • <code>/qpack rename #2 &lt;название&gt;</code>: переименовать конкретный пак по номеру\n\
                 • <code>/qpack use &lt;номер&gt;</code>: переключить активный пак для <code>/qs</code>\n\
                 • <code>/qpack new [название]</code>: создать следующий пак (ответом на первый стикер/сообщение)\n\
                 • <code>/qpos &lt;номер&gt;</code>: переместить стикер на позицию (ответом на стикер)",
            )
            .await?;
        }
    }

    Ok(())
}

/// Handle `qpack:` inline button callbacks (`qpack:new:<token>` and `qpack:use:<chat_id>:<pack_id>`).
pub async fn handle_qpack_callback(
    bot: &AppBot,
    state: &AppState,
    q: &CallbackQuery,
) -> AppResult<()> {
    let Some(data) = q.data.as_deref() else {
        return Ok(());
    };
    let Some(rest) = data.strip_prefix("qpack:") else {
        return Ok(());
    };
    let Some(msg) = q.regular_message() else {
        return Ok(());
    };
    let chat_id = msg.chat.id;

    if chat_id.0 > 0 || !is_chat_admin(bot, chat_id, q.from.id).await {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Управлять стикерпаками могут только администраторы этого чата.")
            .show_alert(true)
            .await;
        return Ok(());
    }

    if let Some(token) = rest.strip_prefix("new:") {
        let Some(pending) = state.pending_pack_creations.remove(token) else {
            let _ = bot
                .answer_callback_query(q.id.clone())
                .text("Кнопка устарела. Отправьте /qs еще раз или используйте /qpack new ответом на сообщение.")
                .show_alert(true)
                .await;
            return Ok(());
        };

        if pending.chat_id != chat_id.0 {
            state
                .pending_pack_creations
                .insert(token.to_owned(), pending);
            let _ = bot
                .answer_callback_query(q.id.clone())
                .text("Эта кнопка относится к другому чату.")
                .show_alert(true)
                .await;
            return Ok(());
        }

        let chat_lock = state
            .pack_locks
            .entry(chat_id.0)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone();
        let _pack_guard = chat_lock.lock().await;

        let created = create_next_pack_locked(
            bot,
            state,
            chat_id,
            &pending.chat_title,
            pending.custom_title.as_deref(),
            Some(q.from.id.0),
            &pending.webp_bytes,
            &pending.emoji_list,
            pending.source_message_id,
        )
        .await;

        drop(_pack_guard);

        match created {
            Ok(pack) => {
                let emoji_preview = pending.emoji_list.join("");
                let done_html = format!(
                    "Создан стикерпак #{}: <a href=\"https://t.me/addstickers/{}\">{}</a> ({}/{MAX_REGULAR_STICKERS_PER_PACK}) {}\n\
                     Новые команды <code>/qs</code> будут сохраняться в него. Переименовать: <code>/qpack rename #{} &lt;название&gt;</code>",
                    pack.pack_index,
                    escape_html(&pack.pack_name),
                    escape_html(&pack.pack_title),
                    pack.sticker_count,
                    escape_html(&emoji_preview),
                    pack.pack_index,
                );
                let _ = bot
                    .edit_message_text(chat_id, msg.id, done_html)
                    .parse_mode(ParseMode::Html)
                    .await;
                let _ = bot
                    .answer_callback_query(q.id.clone())
                    .text("Новый стикерпак создан!")
                    .await;
            }
            Err(PackCreateError::NeedsPrivateStart | PackCreateError::AnonymousNeedsButton) => {
                // Re-insert so the admin can press /start in DM and click the button again
                state
                    .pending_pack_creations
                    .insert(token.to_owned(), pending);
                let _ = bot
                    .answer_callback_query(q.id.clone())
                    .text(format!(
                        "Сначала откройте ЛС с @{} и нажмите /start, потом снова нажмите эту кнопку.",
                        state.bot_username
                    ))
                    .show_alert(true)
                    .await;
            }
            Err(PackCreateError::Upstream(err_text)) => {
                warn!(error = %err_text, chat_id = chat_id.0, "callback qpack:new failed");
                let _ = bot
                    .answer_callback_query(q.id.clone())
                    .text("Не удалось создать стикерпак. Попробуйте еще раз позже.")
                    .show_alert(true)
                    .await;
            }
        }
        return Ok(());
    }

    if let Some(token) = rest.strip_prefix("import:") {
        let Some(pending) = state.pending_pack_imports.remove(token) else {
            let _ = bot
                .answer_callback_query(q.id.clone())
                .text("Кнопка устарела. Отправьте /qpack link или /qpack import еще раз.")
                .show_alert(true)
                .await;
            return Ok(());
        };

        if pending.chat_id != chat_id.0 {
            state.pending_pack_imports.insert(token.to_owned(), pending);
            let _ = bot
                .answer_callback_query(q.id.clone())
                .text("Эта кнопка относится к другому чату.")
                .show_alert(true)
                .await;
            return Ok(());
        }

        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Импорт запущен...")
            .await;

        let progress_html = format!(
            "⏳ Импортирую стикерпак «{}» (<code>{}</code>) в новый пак чата. Это может занять до 30 секунд...",
            escape_html(&pending.source_pack_title),
            escape_html(&pending.source_pack_name),
        );
        let _ = bot
            .edit_message_text(chat_id, msg.id, progress_html)
            .parse_mode(ParseMode::Html)
            .await;

        let bot_c = bot.clone();
        let state_c = state.clone();
        let msg_id = msg.id;
        let caller_uid = q.from.id.0;
        let token_owned = token.to_owned();

        state.tasks.spawn(async move {
            let chat_lock = state_c
                .pack_locks
                .entry(chat_id.0)
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone();
            let _pack_guard = chat_lock.lock().await;

            let res = import_external_pack_locked(
                &bot_c,
                &state_c,
                chat_id,
                &pending.chat_title,
                &pending.source_pack_name,
                Some(caller_uid),
            )
            .await;
            drop(_pack_guard);

            match res {
                Ok(report) => {
                    let done_html = format_import_success_html(&report);
                    let _ = bot_c
                        .edit_message_text(chat_id, msg_id, done_html)
                        .parse_mode(ParseMode::Html)
                        .await;
                }
                Err(PackImportError::NeedsPrivateStart | PackImportError::AnonymousNeedsButton { .. }) => {
                    state_c
                        .pending_pack_imports
                        .insert(token_owned.clone(), pending.clone());
                    let kb = InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::callback(
                        "📥 Повторить импорт",
                        format!("qpack:import:{token_owned}"),
                    )]]);
                    let html = format!(
                        "Сначала откройте ЛС с @{} и нажмите /start (требование Telegram), затем снова нажмите кнопку ниже.",
                        escape_html(&state_c.bot_username),
                    );
                    let _ = bot_c
                        .edit_message_text(chat_id, msg_id, html)
                        .parse_mode(ParseMode::Html)
                        .reply_markup(kb)
                        .await;
                }
                Err(PackImportError::Friendly(reason)) => {
                    let _ = bot_c
                        .edit_message_text(chat_id, msg_id, reason)
                        .parse_mode(ParseMode::Html)
                        .await;
                }
            }
        });
        return Ok(());
    }

    if let Some(use_rest) = rest.strip_prefix("use:")
        && let Some((scope_str, pack_id_str)) = use_rest.split_once(':')
        && let (Ok(scope_id), Ok(pack_id)) = (scope_str.parse::<i64>(), pack_id_str.parse::<i64>())
    {
        if scope_id != chat_id.0 {
            let _ = bot
                .answer_callback_query(q.id.clone())
                .text("Эта панель относится к другому чату.")
                .show_alert(true)
                .await;
            return Ok(());
        }

        let chat_lock = state
            .pack_locks
            .entry(chat_id.0)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone();
        let _pack_guard = chat_lock.lock().await;

        let Some(pack) = quotes::get_pack_by_id(state.db.pool(), chat_id.0, pack_id).await? else {
            drop(_pack_guard);
            let _ = bot
                .answer_callback_query(q.id.clone())
                .text("Стикерпак не найден.")
                .show_alert(true)
                .await;
            return Ok(());
        };

        if let Err(err) = bot.get_sticker_set(&pack.pack_name).await
            && is_stickerset_invalid(&err.to_string())
        {
            let _ = quotes::mark_pack_deleted(state.db.pool(), pack.id).await;
            drop(_pack_guard);
            let _ = bot
                .answer_callback_query(q.id.clone())
                .text("Этот стикерпак уже удален в Telegram.")
                .show_alert(true)
                .await;
            return Ok(());
        }

        quotes::set_active_pack(state.db.pool(), chat_id.0, pack.id).await?;
        let packs = quotes::list_chat_packs(state.db.pool(), chat_id.0).await?;
        drop(_pack_guard);

        let (html, kb) = render_qpack_list_ui(chat_id.0, &packs);
        let mut edit = bot
            .edit_message_text(chat_id, msg.id, html)
            .parse_mode(ParseMode::Html);
        if let Some(markup) = kb {
            edit = edit.reply_markup(markup);
        }
        let _ = edit.await;
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text(format!("Активный пак: #{}", pack.pack_index))
            .await;
    }

    Ok(())
}

enum PackCreateError {
    AnonymousNeedsButton,
    NeedsPrivateStart,
    Upstream(String),
}

#[allow(clippy::too_many_arguments)]
async fn create_next_pack_locked(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    chat_title: &str,
    custom_title: Option<&str>,
    caller_uid: Option<u64>,
    webp_bytes: &[u8],
    emoji_list: &[String],
    source_message_id: Option<i32>,
) -> Result<StickerPackRow, PackCreateError> {
    let is_anon_caller = caller_uid.is_none() || caller_uid == Some(GROUP_ANONYMOUS_BOT_ID);
    let owner_candidates =
        resolve_new_pack_owners(bot, chat_id, caller_uid, state.cfg.telegram.owner_user_id).await;

    if owner_candidates.is_empty() {
        return Err(if is_anon_caller {
            PackCreateError::AnonymousNeedsButton
        } else {
            PackCreateError::NeedsPrivateStart
        });
    }

    let pack_index = quotes::next_pack_index(state.db.pool(), chat_id.0)
        .await
        .map_err(|e| PackCreateError::Upstream(e.to_string()))?;
    let pack_name = make_pack_name(chat_id.0, i64::from(pack_index), &state.bot_username);
    let pack_title = match custom_title {
        Some(t) => t.to_owned(),
        None => build_default_pack_title(chat_title, pack_index, &state.bot_username),
    };

    let mut created_owner = None;
    let mut last_err = None;
    for uid in &owner_candidates {
        let sticker = InputSticker {
            sticker: InputFile::memory(webp_bytes.to_vec()).file_name("quote.webp"),
            format: StickerFormat::Static,
            emoji_list: emoji_list.to_vec(),
            mask_position: None,
            keywords: vec![],
        };
        match bot
            .create_new_sticker_set(UserId(*uid as u64), &pack_name, &pack_title, [sticker])
            .await
        {
            Ok(_) => {
                created_owner = Some(*uid);
                break;
            }
            Err(err) => {
                last_err = Some(err.to_string());
            }
        }
    }

    let Some(owner_uid) = created_owner else {
        let err_str = last_err.unwrap_or_else(|| "unknown stickerpack error".to_owned());
        if is_owner_unavailable(&err_str) {
            return Err(if is_anon_caller {
                PackCreateError::AnonymousNeedsButton
            } else {
                PackCreateError::NeedsPrivateStart
            });
        }
        return Err(PackCreateError::Upstream(err_str));
    };

    let live_set = bot.get_sticker_set(&pack_name).await.ok();
    let initial_count = live_set
        .as_ref()
        .map(|s| s.stickers.len() as i32)
        .unwrap_or(1)
        .max(1);

    let pack = quotes::create_pack_record(
        state.db.pool(),
        chat_id.0,
        pack_index,
        owner_uid,
        &pack_name,
        &pack_title,
        initial_count,
    )
    .await
    .map_err(|e| PackCreateError::Upstream(e.to_string()))?;

    if let Some(last) = live_set.as_ref().and_then(|s| s.stickers.last()) {
        let _ = quotes::record_pack_item(
            state.db.pool(),
            pack.id,
            &last.file.id.0,
            &last.file.unique_id.0,
            chat_id.0,
            source_message_id,
            caller_uid.unwrap_or(owner_uid as u64) as i64,
            Some(initial_count),
        )
        .await;
    }

    Ok(pack)
}

async fn resolve_new_pack_owners(
    bot: &AppBot,
    chat_id: ChatId,
    caller_uid: Option<u64>,
    bot_owner_fallback: Option<i64>,
) -> Vec<i64> {
    let mut out = Vec::new();
    if let Some(uid) = caller_uid
        && uid != GROUP_ANONYMOUS_BOT_ID
        && uid > 0
    {
        out.push(uid as i64);
    } else if let Ok(admins) = bot.get_chat_administrators(chat_id).await
        && let Some(owner) = admins.into_iter().find(|m| {
            matches!(m.kind, ChatMemberKind::Owner(_))
                && !m.user.is_bot
                && m.user.id.0 != GROUP_ANONYMOUS_BOT_ID
        })
    {
        out.push(owner.user.id.0 as i64);
    }

    if let Some(fb) = bot_owner_fallback
        && fb > 0
        && (fb as u64) != GROUP_ANONYMOUS_BOT_ID
        && !out.contains(&fb)
    {
        out.push(fb);
    }
    out
}

/// Alternate candidate owners used to self-heal `sticker_packs.owner_user_id` after `/qpack link`
/// or when a previously stored owner becomes unreachable.
async fn resolve_alternate_pack_owners(
    bot: &AppBot,
    chat_id: ChatId,
    caller_uid: Option<u64>,
    bot_owner_fallback: Option<i64>,
    skip_uid: i64,
) -> Vec<i64> {
    let mut out = Vec::new();
    let mut push_unique = |uid: i64| {
        if uid > 0
            && (uid as u64) != GROUP_ANONYMOUS_BOT_ID
            && uid != skip_uid
            && !out.contains(&uid)
        {
            out.push(uid);
        }
    };

    if let Some(uid) = caller_uid {
        push_unique(uid as i64);
    }

    if let Ok(admins) = bot.get_chat_administrators(chat_id).await {
        for member in &admins {
            if matches!(member.kind, ChatMemberKind::Owner(_)) && !member.user.is_bot {
                push_unique(member.user.id.0 as i64);
            }
        }
        for member in &admins {
            if matches!(member.kind, ChatMemberKind::Administrator(_)) && !member.user.is_bot {
                push_unique(member.user.id.0 as i64);
            }
        }
    }

    if let Some(fb) = bot_owner_fallback {
        push_unique(fb);
    }
    out
}

struct PackImportReport {
    pack: StickerPackRow,
    source_pack_name: String,
    imported_count: usize,
    skipped_non_static: usize,
    truncated_overflow: usize,
    failed_count: usize,
}

enum PackImportError {
    AnonymousNeedsButton {
        source_pack_name: String,
        source_pack_title: String,
    },
    NeedsPrivateStart,
    Friendly(String),
}

async fn import_external_pack_locked(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    chat_title: &str,
    source_pack_name: &str,
    caller_uid: Option<u64>,
) -> Result<PackImportReport, PackImportError> {
    let set = bot.get_sticker_set(source_pack_name).await.map_err(|_| {
        PackImportError::Friendly(format!(
            "Не удалось найти стикерпак <code>{}</code> в Telegram. Проверьте ссылку или короткое имя.",
            escape_html(source_pack_name),
        ))
    })?;

    let mut static_items: Vec<(usize, String, Vec<String>)> = Vec::new();
    let mut skipped_non_static = 0usize;
    for (idx, st) in set.stickers.iter().enumerate() {
        if st.is_animated() || st.is_video() {
            skipped_non_static += 1;
            continue;
        }
        let emojis = extract_emoji_list("", st.emoji.as_deref(), "💜");
        static_items.push((idx, st.file.id.0.clone(), emojis));
    }

    if static_items.is_empty() {
        return Err(PackImportError::Friendly(format!(
            "В паке <a href=\"https://t.me/addstickers/{}\">{}</a> нет статических стикеров для импорта (только анимированные или видео-стикеры).",
            escape_html(&set.name),
            escape_html(&set.title),
        )));
    }

    let truncated_overflow = static_items
        .len()
        .saturating_sub(MAX_REGULAR_STICKERS_PER_PACK as usize);
    static_items.truncate(MAX_REGULAR_STICKERS_PER_PACK as usize);

    let is_anon_caller = caller_uid.is_none() || caller_uid == Some(GROUP_ANONYMOUS_BOT_ID);
    let owner_candidates =
        resolve_new_pack_owners(bot, chat_id, caller_uid, state.cfg.telegram.owner_user_id).await;
    if owner_candidates.is_empty() {
        return Err(if is_anon_caller {
            PackImportError::AnonymousNeedsButton {
                source_pack_name: set.name,
                source_pack_title: set.title,
            }
        } else {
            PackImportError::NeedsPrivateStart
        });
    }

    struct PreparedImportSticker {
        idx: usize,
        webp: Vec<u8>,
        emojis: Vec<String>,
    }

    // Download & normalize all static stickers to strict 512px WebP concurrently while preserving order
    let downloaded: Vec<Option<PreparedImportSticker>> = stream::iter(static_items)
        .map(|(idx, fid, emojis)| async move {
            let raw = download_file_bytes(bot, &fid).await?;
            let img = decode_rgba_bounded_async(raw).await?;
            let (webp, _, _) = tokio::task::spawn_blocking(move || {
                crate::render::encode::encode_webp_sticker(&img, true, false)
            })
            .await
            .ok()?
            .ok()?;
            Some(PreparedImportSticker { idx, webp, emojis })
        })
        .buffer_unordered(4)
        .collect()
        .await;

    let mut prepared: Vec<PreparedImportSticker> = Vec::with_capacity(downloaded.len());
    let mut failed_count = 0usize;
    for item in downloaded {
        match item {
            Some(st) => prepared.push(st),
            None => failed_count += 1,
        }
    }
    prepared.sort_by_key(|st| st.idx);

    if prepared.is_empty() {
        return Err(PackImportError::Friendly(
            "Не удалось скачать и подготовить стикеры из исходного пака. Попробуйте еще раз позже."
                .to_owned(),
        ));
    }

    let pack_index = quotes::next_pack_index(state.db.pool(), chat_id.0)
        .await
        .map_err(|_| {
            PackImportError::Friendly("Ошибка базы данных при создании стикерпака.".to_owned())
        })?;
    let pack_name = make_pack_name(chat_id.0, i64::from(pack_index), &state.bot_username);
    let pack_title =
        sanitize_import_pack_title(&set.title, chat_title, pack_index, &state.bot_username);

    let first_len = prepared.len().min(MAX_CREATE_STICKER_SET_BATCH);
    let mut created_owner = None;
    let mut last_err = None;
    for uid in &owner_candidates {
        let initial_stickers: Vec<InputSticker> = prepared[..first_len]
            .iter()
            .enumerate()
            .map(|(i, st)| InputSticker {
                sticker: InputFile::memory(st.webp.clone()).file_name(format!("s{i}.webp")),
                format: StickerFormat::Static,
                emoji_list: st.emojis.clone(),
                mask_position: None,
                keywords: vec![],
            })
            .collect();
        match bot
            .create_new_sticker_set(
                UserId(*uid as u64),
                &pack_name,
                &pack_title,
                initial_stickers,
            )
            .await
        {
            Ok(_) => {
                created_owner = Some(*uid);
                break;
            }
            Err(err) => {
                last_err = Some(err.to_string());
            }
        }
    }

    let Some(owner_uid) = created_owner else {
        let err_str = last_err.unwrap_or_else(|| "unknown import error".to_owned());
        if is_owner_unavailable(&err_str) {
            return Err(if is_anon_caller {
                PackImportError::AnonymousNeedsButton {
                    source_pack_name: set.name,
                    source_pack_title: set.title,
                }
            } else {
                PackImportError::NeedsPrivateStart
            });
        }
        warn!(error = %err_str, chat_id = chat_id.0, source = %set.name, "import createNewStickerSet failed");
        return Err(PackImportError::Friendly(
            "Не удалось создать импортированный стикерпак в Telegram. Попробуйте еще раз позже."
                .to_owned(),
        ));
    };

    let mut imported_count = first_len;
    let rest_slice = &prepared[first_len..];
    for (offset, st) in rest_slice.iter().enumerate() {
        if rest_slice.len() > 15 && offset > 0 {
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        let sticker = InputSticker {
            sticker: InputFile::memory(st.webp.clone())
                .file_name(format!("s{}.webp", first_len + offset)),
            format: StickerFormat::Static,
            emoji_list: st.emojis.clone(),
            mask_position: None,
            keywords: vec![],
        };
        match bot
            .add_sticker_to_set(UserId(owner_uid as u64), &pack_name, sticker)
            .await
        {
            Ok(_) => imported_count += 1,
            Err(err) => {
                let err_str = err.to_string();
                if is_stickerset_full(&err_str) {
                    break;
                }
                debug!(error = %err_str, pack_name = %pack_name, "import addStickerToSet skipped one item");
                failed_count += 1;
            }
        }
    }

    let live_count = bot
        .get_sticker_set(&pack_name)
        .await
        .ok()
        .map(|s| s.stickers.len() as i32)
        .unwrap_or(imported_count as i32)
        .max(1);

    let pack = quotes::create_pack_record(
        state.db.pool(),
        chat_id.0,
        pack_index,
        owner_uid,
        &pack_name,
        &pack_title,
        live_count,
    )
    .await
    .map_err(|_| {
        PackImportError::Friendly(
            "Стикерпак создан в Telegram, но не удалось сохранить запись в базе данных.".to_owned(),
        )
    })?;

    Ok(PackImportReport {
        pack,
        source_pack_name: set.name,
        imported_count,
        skipped_non_static,
        truncated_overflow,
        failed_count,
    })
}

fn format_import_success_html(report: &PackImportReport) -> String {
    let mut notes = Vec::new();
    if report.skipped_non_static > 0 {
        notes.push(format!(
            "пропущено анимированных/видео: {}",
            report.skipped_non_static
        ));
    }
    if report.truncated_overflow > 0 {
        notes.push(format!("сверх лимита 120: {}", report.truncated_overflow));
    }
    if report.failed_count > 0 {
        notes.push(format!("не загрузилось: {}", report.failed_count));
    }
    let notes_line = if notes.is_empty() {
        String::new()
    } else {
        format!("\nПримечание: {}.", notes.join(", "))
    };
    format!(
        "Импорт из <code>{}</code> завершен! ✅\n\
         Новый активный стикерпак #{}: <a href=\"https://t.me/addstickers/{}\">{}</a> ({}/{MAX_REGULAR_STICKERS_PER_PACK}, перенесено {} шт.).{notes_line}\n\
         Все новые команды <code>/qs</code> будут сохраняться в него.",
        escape_html(&report.source_pack_name),
        report.pack.pack_index,
        escape_html(&report.pack.pack_name),
        escape_html(&report.pack.pack_title),
        report.pack.sticker_count,
        report.imported_count,
    )
}

async fn prepare_sticker_source(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    replied: &Message,
    settings: &QuoteSettings,
) -> Result<(Vec<u8>, Option<String>), String> {
    if let Some(sticker) = replied.sticker() {
        if sticker.is_animated() || sticker.is_video() {
            return Err(
                "В стикерпак цитат можно добавлять только статические стикеры, фото или текстовые цитаты."
                    .to_owned(),
            );
        }
        let raw = download_file_bytes(bot, &sticker.file.id.0)
            .await
            .ok_or_else(|| "Не удалось скачать стикер.".to_owned())?;
        let img = decode_rgba_bounded_async(raw).await.ok_or_else(|| {
            "Не удалось декодировать стикер (неподдерживаемый формат или слишком большой размер)."
                .to_owned()
        })?;
        let bytes = tokio::task::spawn_blocking(move || {
            crate::render::encode::encode_webp_sticker(&img, true, false)
        })
        .await
        .map_err(|_| "Не удалось перекодировать стикер.".to_owned())?
        .map_err(|_| "Не удалось перекодировать стикер в WebP.".to_owned())?
        .0;
        return Ok((bytes, sticker.emoji.clone()));
    }

    // Direct photo or JPEG/PNG image document without text caption -> save raw 512px sticker (1:1 with @QuotLyBot)
    if is_caption_empty_or_emoji_only(replied.caption()) {
        if let Some(photos) = replied.photo()
            && let Some(best) = photos.iter().max_by_key(|p| p.width)
        {
            let raw = download_file_bytes(bot, &best.file.id.0)
                .await
                .ok_or_else(|| "Не удалось скачать изображение.".to_owned())?;
            let img = decode_rgba_bounded_async(raw).await.ok_or_else(|| {
                "Изображение слишком большое или имеет неподдерживаемый формат.".to_owned()
            })?;
            let bytes = tokio::task::spawn_blocking(move || {
                crate::render::encode::encode_webp_sticker(&img, true, true)
            })
            .await
            .map_err(|_| "Не удалось сконвертировать фото в стикер.".to_owned())?
            .map_err(|_| "Не удалось закодировать фото в WebP.".to_owned())?
            .0;
            return Ok((bytes, replied.caption().map(str::to_owned)));
        }

        if let Some(doc) = replied.document()
            && let Some(mime) = doc.mime_type.as_ref()
            && matches!(mime.as_ref(), "image/jpeg" | "image/png")
        {
            let raw = download_file_bytes(bot, &doc.file.id.0)
                .await
                .ok_or_else(|| "Не удалось скачать файл изображения.".to_owned())?;
            let img = decode_rgba_bounded_async(raw).await.ok_or_else(|| {
                "Изображение слишком большое или имеет неподдерживаемый формат.".to_owned()
            })?;
            let bytes = tokio::task::spawn_blocking(move || {
                crate::render::encode::encode_webp_sticker(&img, true, true)
            })
            .await
            .map_err(|_| "Не удалось сконвертировать файл в стикер.".to_owned())?
            .map_err(|_| "Не удалось закодировать файл в WebP.".to_owned())?
            .0;
            return Ok((bytes, replied.caption().map(str::to_owned)));
        }
    }

    // Fallback superset: render the replied message directly as a quote sticker at strict 512px max edge
    let archived = match archive::get_message(state.db.pool(), chat_id.0, replied.id.0).await {
        Ok(Some(row)) => row,
        _ => message_to_archived(replied),
    };
    let include_media =
        settings.include_media || replied.photo().is_some() || replied.document().is_some();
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
        },
    )
    .await;
    let twemoji_texts = collect_twemoji_texts(&bubbles);
    let twemoji_map = state
        .assets
        .prefetch_twemojis_for_texts(twemoji_texts)
        .await;
    let rendered = state
        .renderer
        .render(QuoteRenderJob {
            messages: bubbles,
            scale: settings.scale,
            style: QuoteBubbleStyle::from_db(&settings.bubble_style),
            output_format: QuoteOutputFormat::WebpSticker {
                exact_512_edge: true,
            },
            show_role_badge: settings.show_role_badge,
            show_topic_badge: settings.show_topic_badge,
            smart_crop: settings.smart_crop,
            twemoji_map,
        })
        .await
        .map_err(|_| "Не удалось отрендерить цитату для стикерпака.".to_owned())?;
    Ok((rendered.bytes, None))
}

fn store_pending_pack(state: &AppState, pending: PendingPackCreation) -> String {
    let token = format!("{:016x}", rand::rng().random::<u64>());
    state.pending_pack_creations.insert(token.clone(), pending);
    token
}

fn store_pending_import(state: &AppState, pending: PendingPackImport) -> String {
    let token = format!("{:016x}", rand::rng().random::<u64>());
    state.pending_pack_imports.insert(token.clone(), pending);
    token
}

async fn send_html_returning(
    bot: &AppBot,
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
        Err(err) if thread_id.is_some() && is_thread_not_found(&err) => Ok(build(None).await?),
        Err(err) => Err(err.into()),
    }
}

async fn send_pack_full_prompt(
    bot: &AppBot,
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
    let kb = InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::callback(
        format!("➕ Создать стикерпак #{next_idx}"),
        format!("qpack:new:{token}"),
    )]]);
    send_html_with_kb(bot, chat_id, thread_id, reply_to, &html, kb).await
}

async fn send_deleted_pack_prompt(
    bot: &AppBot,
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
    let kb = InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::callback(
        format!("➕ Создать стикерпак #{next_idx}"),
        format!("qpack:new:{token}"),
    )]]);
    send_html_with_kb(bot, chat_id, thread_id, reply_to, &html, kb).await
}

async fn send_owner_unreachable_prompt(
    bot: &AppBot,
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
    let kb = InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::callback(
        format!("➕ Создать стикерпак #{next_idx}"),
        format!("qpack:new:{token}"),
    )]]);
    send_html_with_kb(bot, chat_id, thread_id, reply_to, &html, kb).await
}

fn render_qpack_list_ui(
    chat_id: i64,
    packs: &[StickerPackRow],
) -> (String, Option<InlineKeyboardMarkup>) {
    if packs.is_empty() {
        return (
            "У этого чата еще нет стикерпаков.\n\
             Ответьте командой <code>/qs</code> на стикер, фото или сообщение, чтобы создать первый стикерпак группы."
                .to_owned(),
            None,
        );
    }

    let mut text = String::from("<b>📦 Стикерпаки чата</b>\n\n");
    let mut rows: Vec<Vec<InlineKeyboardButton>> = Vec::new();
    let mut current_row: Vec<InlineKeyboardButton> = Vec::new();

    for p in packs {
        let mut status = Vec::new();
        if p.is_active {
            status.push("активный");
        }
        if p.sticker_count >= MAX_REGULAR_STICKERS_PER_PACK {
            status.push("заполнен");
        }
        if p.owner_unreachable {
            status.push("владелец недоступен");
        }
        let status_badge = if status.is_empty() {
            String::new()
        } else {
            format!(" ({})", status.join(", "))
        };
        let marker = if p.is_active { "✅" } else { "▫️" };
        text.push_str(&format!(
            "{marker} <b>#{}</b> <a href=\"https://t.me/addstickers/{}\">{}</a> — {}/{MAX_REGULAR_STICKERS_PER_PACK}{status_badge}\n",
            p.pack_index,
            escape_html(&p.pack_name),
            escape_html(&p.pack_title),
            p.sticker_count,
        ));

        if !p.is_active && !p.owner_unreachable {
            current_row.push(InlineKeyboardButton::callback(
                format!("Выбрать #{}", p.pack_index),
                format!("qpack:use:{chat_id}:{}", p.id),
            ));
            if current_row.len() == 2 {
                rows.push(std::mem::take(&mut current_row));
            }
        }
    }
    if !current_row.is_empty() {
        rows.push(current_row);
    }

    text.push_str(
        "\nКоманды:\n\
         • <code>/qpack link &lt;ссылка_или_имя&gt;</code>: привязать пак (или ответом на стикер)\n\
         • <code>/qpack import &lt;ссылка_или_имя&gt;</code>: импортировать чужой пак в новый пак чата\n\
         • <code>/qpack rename [#номер] &lt;название&gt;</code>: переименовать пак\n\
         • <code>/qpack use &lt;номер&gt;</code>: сделать активным для <code>/qs</code>\n\
         • <code>/qpack new [название]</code>: создать новый том (ответом на стикер/сообщение)\n\
         • <code>/qpos &lt;номер&gt;</code>: переместить стикер в паке",
    );

    let kb = if rows.is_empty() {
        None
    } else {
        Some(InlineKeyboardMarkup::new(rows))
    };
    (text, kb)
}

async fn send_html_with_kb(
    bot: &AppBot,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<teloxide::types::MessageId>,
    html: &str,
    kb: InlineKeyboardMarkup,
) -> AppResult<()> {
    let no_preview = LinkPreviewOptions {
        is_disabled: true,
        url: None,
        prefer_small_media: false,
        prefer_large_media: false,
        show_above_text: false,
    };

    let build = |tid: Option<ThreadId>, markup: InlineKeyboardMarkup| {
        let mut req = bot
            .send_message(chat_id, html)
            .parse_mode(ParseMode::Html)
            .link_preview_options(no_preview.clone())
            .reply_markup(markup);
        if let Some(t) = tid {
            req = req.message_thread_id(t);
        }
        if let Some(r) = reply_to {
            req = req.reply_parameters(ReplyParameters::new(r).allow_sending_without_reply());
        }
        req
    };

    match build(thread_id, kb.clone()).await {
        Ok(_) => Ok(()),
        Err(err) if thread_id.is_some() && is_thread_not_found(&err) => {
            build(None, kb).await?;
            Ok(())
        }
        Err(err) => Err(err.into()),
    }
}

fn is_stickerset_full(err_text: &str) -> bool {
    let u = err_text.to_uppercase();
    u.contains("STICKERS_TOO_MUCH")
        || u.contains("TOO_MUCH")
        || u.contains("TOO MANY")
        || u.contains("STICKER SET FULL")
}

fn is_stickerset_invalid(err_text: &str) -> bool {
    err_text.to_uppercase().contains("STICKERSET_INVALID")
}

fn is_sticker_not_found(err_text: &str) -> bool {
    let u = err_text.to_uppercase();
    u.contains("STICKER_INVALID") || u.contains("STICKERSET_INVALID") || u.contains("NOT FOUND")
}

fn is_owner_unavailable(err_text: &str) -> bool {
    let u = err_text.to_uppercase();
    u.contains("PEER_ID_INVALID")
        || u.contains("USER_ID_INVALID")
        || u.contains("USER_IS_DEACTIVATED")
        || u.contains("BOT WAS BLOCKED")
        || u.contains("HAVE NO ACCESS TO THE USER")
        || u.contains("USER NOT FOUND")
}

fn is_title_invalid(err_text: &str) -> bool {
    let u = err_text.to_uppercase();
    u.contains("STICKERSET_TITLE_INVALID") || u.contains("TITLE_INVALID")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StickerTopFilter {
    All,
    Days7,
    Days30,
    ChatPacks,
    Packs,
}

impl StickerTopFilter {
    fn as_code(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Days7 => "7d",
            Self::Days30 => "30d",
            Self::ChatPacks => "pack",
            Self::Packs => "packs",
        }
    }
}

fn parse_qtop_filter(raw: &str) -> StickerTopFilter {
    match raw
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_lowercase()
        .as_str()
    {
        "7d" | "7" | "week" | "неделя" => StickerTopFilter::Days7,
        "30d" | "30" | "month" | "месяц" => StickerTopFilter::Days30,
        "pack" | "chat" | "наш" | "пак" => StickerTopFilter::ChatPacks,
        "packs" | "sets" | "паки" => StickerTopFilter::Packs,
        _ => StickerTopFilter::All,
    }
}

/// Handle `/qtop [7d|30d|pack|packs]` (aliases `/stickertop`, `/top_stickers`) —
/// strictly usage-based top stickers & packs in a group (zero ratings/voting).
pub async fn handle_sticker_top_command(
    bot: &AppBot,
    state: &AppState,
    msg: &Message,
    args: &str,
) -> AppResult<()> {
    let chat_id = msg.chat.id;
    let thread_id = msg.thread_id;

    if chat_id.0 > 0 {
        send_html(
            bot,
            chat_id,
            thread_id,
            Some(msg.id),
            "Команда <code>/qtop</code> работает только в групповых чатах.",
        )
        .await?;
        return Ok(());
    }

    let filter = parse_qtop_filter(args);
    let (html, kb) = build_qtop_ui(state, chat_id.0, filter).await?;
    send_html_with_kb(bot, chat_id, thread_id, Some(msg.id), &html, kb).await
}

/// Handle `qtop:<chat_id>:<filter>:<view|send3|send5>` inline callbacks.
pub async fn handle_qtop_callback(
    bot: &AppBot,
    state: &AppState,
    q: &CallbackQuery,
) -> AppResult<()> {
    let Some(data) = q.data.as_deref() else {
        return Ok(());
    };
    let Some(rest) = data.strip_prefix("qtop:") else {
        return Ok(());
    };
    let mut parts = rest.splitn(3, ':');
    let (Some(scope_str), Some(filter_str), Some(action)) =
        (parts.next(), parts.next(), parts.next())
    else {
        return Ok(());
    };
    let Ok(scope_id) = scope_str.parse::<i64>() else {
        return Ok(());
    };
    let Some(msg) = q.regular_message() else {
        return Ok(());
    };
    let chat_id = msg.chat.id;
    let thread_id = msg.thread_id;

    if chat_id.0 != scope_id {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Эта панель относится к другому чату.")
            .show_alert(true)
            .await;
        return Ok(());
    }

    let filter = parse_qtop_filter(filter_str);

    match action {
        "view" => {
            let (html, kb) = build_qtop_ui(state, scope_id, filter).await?;
            let _ = bot
                .edit_message_text(chat_id, msg.id, html)
                .parse_mode(ParseMode::Html)
                .reply_markup(kb)
                .await;
            let _ = bot.answer_callback_query(q.id.clone()).await;
        }
        "send3" | "send5" => {
            let count = if action == "send5" { 5 } else { 3 };
            let cooldowns = QTOP_SEND_COOLDOWNS.get_or_init(DashMap::new);
            let now = Instant::now();
            if let Some(prev) = cooldowns.get(&scope_id)
                && now.duration_since(*prev) < Duration::from_secs(QTOP_SEND_COOLDOWN_SECS)
            {
                let _ = bot
                    .answer_callback_query(q.id.clone())
                    .text("Подождите несколько секунд перед повторной отправкой топа стикеров.")
                    .show_alert(true)
                    .await;
                return Ok(());
            }
            cooldowns.insert(scope_id, now);

            let rows = fetch_qtop_stickers(state, scope_id, filter, count).await?;
            if rows.is_empty() {
                let _ = bot
                    .answer_callback_query(q.id.clone())
                    .text("Нет стикеров для отправки в выбранном периоде.")
                    .show_alert(true)
                    .await;
                return Ok(());
            }

            let _ = bot
                .answer_callback_query(q.id.clone())
                .text(format!("Отправляю топ-{}...", rows.len()))
                .await;

            let bot_c = bot.clone();
            state.tasks.spawn(async move {
                for (idx, row) in rows.into_iter().enumerate() {
                    if row.file_id.is_empty() {
                        continue;
                    }
                    if idx > 0 {
                        tokio::time::sleep(Duration::from_millis(220)).await;
                    }
                    let mut req = bot_c
                        .send_sticker(chat_id, InputFile::file_id(FileId(row.file_id.clone())));
                    if let Some(tid) = thread_id {
                        req = req.message_thread_id(tid);
                    }
                    match req.await {
                        Ok(_) => {}
                        Err(err) if thread_id.is_some() && is_thread_not_found(&err) => {
                            let _ = bot_c
                                .send_sticker(chat_id, InputFile::file_id(FileId(row.file_id)))
                                .await;
                        }
                        Err(err) => {
                            debug!(error = %err, chat_id = chat_id.0, "failed sending qtop sticker");
                        }
                    }
                }
            });
        }
        _ => {}
    }

    Ok(())
}

async fn fetch_qtop_stickers(
    state: &AppState,
    chat_id: i64,
    filter: StickerTopFilter,
    limit: i64,
) -> AppResult<Vec<StickerUsageRow>> {
    let (since, pack_only) = match filter {
        StickerTopFilter::All => (None, false),
        StickerTopFilter::Days7 => (Some(Utc::now() - ChronoDuration::days(7)), false),
        StickerTopFilter::Days30 => (Some(Utc::now() - ChronoDuration::days(30)), false),
        StickerTopFilter::ChatPacks => (None, true),
        StickerTopFilter::Packs => return Ok(Vec::new()),
    };
    quotes::get_top_used_stickers(state.db.pool(), chat_id, since, pack_only, limit).await
}

async fn build_qtop_ui(
    state: &AppState,
    chat_id: i64,
    filter: StickerTopFilter,
) -> AppResult<(String, InlineKeyboardMarkup)> {
    let (html, sticker_count) = match filter {
        StickerTopFilter::Packs => {
            let packs = quotes::get_top_used_packs(state.db.pool(), chat_id, 10).await?;
            (render_qtop_packs_html(&packs), 0usize)
        }
        other => {
            let rows = fetch_qtop_stickers(state, chat_id, other, 10).await?;
            let cnt = rows.len();
            (render_qtop_stickers_html(other, &rows), cnt)
        }
    };

    let tab = |f: StickerTopFilter, label: &str| {
        let caption = if f == filter {
            format!("• {label}")
        } else {
            label.to_owned()
        };
        InlineKeyboardButton::callback(caption, format!("qtop:{chat_id}:{}:view", f.as_code()))
    };

    let mut rows = vec![
        vec![
            tab(StickerTopFilter::All, "Все время"),
            tab(StickerTopFilter::Days7, "7 дней"),
            tab(StickerTopFilter::Days30, "30 дней"),
        ],
        vec![
            tab(StickerTopFilter::ChatPacks, "Паки чата"),
            tab(StickerTopFilter::Packs, "Топ паков"),
        ],
    ];

    if filter != StickerTopFilter::Packs && sticker_count > 0 {
        let mut send_row = vec![InlineKeyboardButton::callback(
            format!("📤 Показать топ-{}", sticker_count.min(3)),
            format!("qtop:{chat_id}:{}:send3", filter.as_code()),
        )];
        if sticker_count >= 5 {
            send_row.push(InlineKeyboardButton::callback(
                "📤 Показать топ-5",
                format!("qtop:{chat_id}:{}:send5", filter.as_code()),
            ));
        }
        rows.push(send_row);
    }

    Ok((html, InlineKeyboardMarkup::new(rows)))
}

fn render_qtop_stickers_html(filter: StickerTopFilter, rows: &[StickerUsageRow]) -> String {
    let title = match filter {
        StickerTopFilter::All => "📊 <b>Топ стикеров чата (за все время)</b>",
        StickerTopFilter::Days7 => "📊 <b>Топ стикеров чата (за 7 дней)</b>",
        StickerTopFilter::Days30 => "📊 <b>Топ стикеров чата (за 30 дней)</b>",
        StickerTopFilter::ChatPacks => "📊 <b>Топ стикеров из паков чата</b>",
        StickerTopFilter::Packs => "📦 <b>Топ стикерпаков чата</b>",
    };

    if rows.is_empty() {
        let empty = if filter == StickerTopFilter::ChatPacks {
            "Стикеры из паков этого чата пока не отправляли. Сохраните стикеры через <code>/qs</code> и используйте их в группе."
        } else {
            "За выбранный период в этом чате еще не отправляли стикеры."
        };
        return format!("{title}\n\n{empty}");
    }

    let mut out = format!("{title}\n<i>Ранжирование только по числу отправок в группе</i>\n\n");
    for (idx, row) in rows.iter().enumerate() {
        let rank = match idx {
            0 => "🥇".to_owned(),
            1 => "🥈".to_owned(),
            2 => "🥉".to_owned(),
            n => format!("<b>{}.</b>", n + 1),
        };
        let emoji = row
            .emoji
            .as_deref()
            .filter(|e| !e.trim().is_empty())
            .unwrap_or("🏷");
        let pack_label = match row.set_name.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(sn) => format!(
                "<a href=\"https://t.me/addstickers/{}\">{}</a>",
                escape_html(sn),
                escape_html(sn),
            ),
            None => "без пака".to_owned(),
        };
        out.push_str(&format!(
            "{rank} {} {pack_label} · {}\n",
            escape_html(emoji),
            format_ru_uses(row.use_count),
        ));
    }
    out
}

fn render_qtop_packs_html(packs: &[TopPackUsageRow]) -> String {
    let title = "📦 <b>Топ стикерпаков чата по использованию</b>";
    if packs.is_empty() {
        return format!(
            "{title}\n\nСтатистика по стикерпакам появится после первых отправленных стикеров."
        );
    }

    let mut out = format!("{title}\n<i>Суммарное число отправок из каждого пака</i>\n\n");
    for (idx, p) in packs.iter().enumerate() {
        let rank = match idx {
            0 => "🥇".to_owned(),
            1 => "🥈".to_owned(),
            2 => "🥉".to_owned(),
            n => format!("<b>{}.</b>", n + 1),
        };
        out.push_str(&format!(
            "{rank} <a href=\"https://t.me/addstickers/{}\">{}</a> · {} ({} шт.)\n",
            escape_html(&p.set_name),
            escape_html(&p.set_name),
            format_ru_uses(p.total_uses),
            p.unique_stickers,
        ));
    }
    out
}

fn format_ru_uses(n: i64) -> String {
    let abs = n.unsigned_abs();
    let rem100 = abs % 100;
    let rem10 = abs % 10;
    let word = if (11..=14).contains(&rem100) {
        "раз"
    } else if matches!(rem10, 2..=4) {
        "раза"
    } else {
        "раз"
    };
    format!("{n} {word}")
}

/// Interactive `/qsettings` inline keyboard menu.
pub async fn handle_qsettings_command(
    bot: &AppBot,
    state: &AppState,
    msg: &Message,
) -> AppResult<()> {
    let chat_id = msg.chat.id;
    let thread_id = msg.thread_id;

    if !is_message_from_chat_admin(bot, msg).await {
        send_html(
            bot,
            chat_id,
            thread_id,
            Some(msg.id),
            "Менять настройки цитат в группе могут только администраторы.",
        )
        .await?;
        return Ok(());
    }

    let settings =
        quotes::get_or_default_settings(state.db.pool(), chat_id.0, state.cfg.quotes.default_scale)
            .await?;
    let (text, kb) = render_qsettings_ui(&settings);

    let mut req = bot
        .send_message(chat_id, text)
        .parse_mode(ParseMode::Html)
        .reply_markup(kb);
    if let Some(tid) = thread_id {
        req = req.message_thread_id(tid);
    }
    if let Err(err) = req.await {
        if thread_id.is_some() && crate::bot::telegram::is_thread_not_found(&err) {
            let (text2, kb2) = render_qsettings_ui(&settings);
            bot.send_message(chat_id, text2)
                .parse_mode(ParseMode::Html)
                .reply_markup(kb2)
                .await?;
        } else {
            return Err(err.into());
        }
    }
    Ok(())
}

pub async fn handle_qsettings_callback(
    bot: &AppBot,
    state: &AppState,
    q: &CallbackQuery,
) -> AppResult<()> {
    let Some(data) = q.data.as_deref() else {
        return Ok(());
    };
    let Some(rest) = data.strip_prefix("qset:") else {
        return Ok(());
    };
    let Some((scope_str, action)) = rest.split_once(':') else {
        return Ok(());
    };
    let Ok(scope_id) = scope_str.parse::<i64>() else {
        return Ok(());
    };

    let Some(msg) = q.regular_message() else {
        return Ok(());
    };
    if msg.chat.id.0 != scope_id {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Эта панель настроек относится к другому чату.")
            .show_alert(true)
            .await;
        return Ok(());
    }

    if scope_id > 0 && (q.from.id.0 as i64) != scope_id {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Нельзя менять чужие личные настройки цитат.")
            .show_alert(true)
            .await;
        return Ok(());
    }

    if scope_id < 0 && !is_chat_admin(bot, ChatId(scope_id), q.from.id).await {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Менять настройки цитат могут только администраторы чата.")
            .show_alert(true)
            .await;
        return Ok(());
    }

    let mut settings =
        quotes::get_or_default_settings(state.db.pool(), scope_id, state.cfg.quotes.default_scale)
            .await?;

    match action {
        "fmt" => {
            settings.output_format = match settings.output_format.as_str() {
                "webp" => "img".to_owned(),
                "img" | "image" => "png".to_owned(),
                _ => "webp".to_owned(),
            };
        }
        "style" => {
            settings.bubble_style = if settings.bubble_style.eq_ignore_ascii_case("classic") {
                "glass".to_owned()
            } else {
                "classic".to_owned()
            };
        }
        "bg" => {
            settings.backdrop_style = match settings.backdrop_style.as_str() {
                "aurora" => "mesh".to_owned(),
                "mesh" => "doodle".to_owned(),
                _ => "aurora".to_owned(),
            };
        }
        "partial" => {
            settings.partial_quote_mode = match settings.partial_quote_mode.as_str() {
                "framed" => "plain".to_owned(),
                "plain" => "off".to_owned(),
                _ => "framed".to_owned(),
            };
        }
        "topic" => settings.show_topic_badge = !settings.show_topic_badge,
        "reply" => settings.include_reply = !settings.include_reply,
        "media" => settings.include_media = !settings.include_media,
        "crop" => settings.smart_crop = !settings.smart_crop,
        "role" => settings.show_role_badge = !settings.show_role_badge,
        "scale" => {
            settings.scale = if settings.scale < 1.5 {
                2.0
            } else if settings.scale < 2.5 {
                3.0
            } else {
                1.0
            };
        }
        "emoji" => {
            const EMOJIS: &[&str] = &["💜", "💬", "🔥", "😂", "⭐", "🗿"];
            let idx = EMOJIS
                .iter()
                .position(|&e| e == settings.sticker_emoji)
                .map(|i| (i + 1) % EMOJIS.len())
                .unwrap_or(0);
            settings.sticker_emoji = EMOJIS[idx].to_owned();
        }
        "reset" => {
            settings = QuoteSettings::default_for(scope_id, state.cfg.quotes.default_scale);
        }
        _ => return Ok(()),
    }

    quotes::upsert_settings(state.db.pool(), &settings).await?;
    let (text, kb) = render_qsettings_ui(&settings);

    if let Some(msg) = q.regular_message() {
        let _ = bot
            .edit_message_text(msg.chat.id, msg.id, text)
            .parse_mode(ParseMode::Html)
            .reply_markup(kb)
            .await;
    }
    let _ = bot
        .answer_callback_query(q.id.clone())
        .text("Сохранено")
        .await;
    Ok(())
}

fn render_qsettings_ui(s: &QuoteSettings) -> (String, InlineKeyboardMarkup) {
    let on_off = |b: bool| if b { "Вкл." } else { "Выкл." };
    let fmt_label = match s.output_format.as_str() {
        "png" => "PNG без фона",
        "img" | "image" => "Фото на фоне",
        _ => "Стикер WebP",
    };
    let style_label = match QuoteBubbleStyle::from_db(&s.bubble_style) {
        QuoteBubbleStyle::Glass => "Стекло",
        QuoteBubbleStyle::Classic => "Классика",
    };
    let bg_label = match QuoteBackdrop::from_db(&s.backdrop_style) {
        QuoteBackdrop::Aurora => "Аврора",
        QuoteBackdrop::Mesh => "Меш",
        QuoteBackdrop::Doodle => "Дудл",
    };
    let partial_label = match PartialQuoteMode::from_db(&s.partial_quote_mode) {
        PartialQuoteMode::Framed => "В рамке",
        PartialQuoteMode::Plain => "Текст",
        PartialQuoteMode::Off => "Выкл.",
    };
    let text = format!(
        "⚙️ <b>Настройки цитат</b>\n\
         Изменения действуют на каждую новую цитату в этом чате.\n\
         Стиль: <i>{style_label}</i> · Фон (/q i, /q s): <i>{bg_label}</i> · Эмодзи: <i>Twemoji + Telegram Custom</i>"
    );

    let sc = s.scope_id;
    let kb = InlineKeyboardMarkup::new(vec![
        vec![
            InlineKeyboardButton::callback(
                format!("🖥 Формат: {fmt_label}"),
                format!("qset:{sc}:fmt"),
            ),
            InlineKeyboardButton::callback(
                format!("🔍 Масштаб: {:.0}x", s.scale),
                format!("qset:{sc}:scale"),
            ),
        ],
        vec![
            InlineKeyboardButton::callback(
                format!("✨ Стиль: {style_label}"),
                format!("qset:{sc}:style"),
            ),
            InlineKeyboardButton::callback(format!("🎨 Фон: {bg_label}"), format!("qset:{sc}:bg")),
        ],
        vec![
            InlineKeyboardButton::callback(
                format!("❝ Цитата: {partial_label}"),
                format!("qset:{sc}:partial"),
            ),
            InlineKeyboardButton::callback(
                format!("📌 Тема форума: {}", on_off(s.show_topic_badge)),
                format!("qset:{sc}:topic"),
            ),
        ],
        vec![
            InlineKeyboardButton::callback(
                format!("💬 Ответ (/q r): {}", on_off(s.include_reply)),
                format!("qset:{sc}:reply"),
            ),
            InlineKeyboardButton::callback(
                format!("📎 Медиа (/q m): {}", on_off(s.include_media)),
                format!("qset:{sc}:media"),
            ),
        ],
        vec![
            InlineKeyboardButton::callback(
                format!("🖼 Умная обрезка (/q c): {}", on_off(s.smart_crop)),
                format!("qset:{sc}:crop"),
            ),
            InlineKeyboardButton::callback(
                format!("🏷 Роль автора: {}", on_off(s.show_role_badge)),
                format!("qset:{sc}:role"),
            ),
        ],
        vec![
            InlineKeyboardButton::callback(
                format!("💟 Эмодзи пака: {}", s.sticker_emoji),
                format!("qset:{sc}:emoji"),
            ),
            InlineKeyboardButton::callback("↩️ Сбросить", format!("qset:{sc}:reset")),
        ],
    ]);
    (text, kb)
}

struct HydrateOptions {
    include_reply: bool,
    include_media: bool,
    text_only: bool,
    allow_album_collage: bool,
    fetch_albums_from_db: bool,
    show_role_badge: bool,
    show_topic_badge: bool,
    first_quote_override: Option<(PartialQuoteMode, QuotedFragment)>,
}

struct BubbleSource {
    primary: ArchivedMessage,
    album_file_ids: Vec<String>,
    quoted_override: Option<(PartialQuoteMode, QuotedFragment)>,
}

async fn collapse_album_sources(
    pool: &sqlx::PgPool,
    items: &[ArchivedMessage],
    opts: &HydrateOptions,
) -> Vec<BubbleSource> {
    let mut out = Vec::with_capacity(items.len());
    let mut seen_groups: HashSet<String> = HashSet::new();

    for msg in items {
        if let Some(mgid) = msg.media_group_id.as_deref()
            && !mgid.is_empty()
        {
            if !seen_groups.insert(mgid.to_owned()) {
                continue;
            }
            let mut album_rows: Vec<ArchivedMessage> = if opts.fetch_albums_from_db {
                archive::get_album_messages(pool, msg.chat_id, mgid, 10)
                    .await
                    .unwrap_or_default()
            } else {
                Vec::new()
            };

            // Merge in-memory items from the same media_group_id (covers DM forwards and unarchived items)
            for cand in items {
                if cand.media_group_id.as_deref() == Some(mgid)
                    && !album_rows.iter().any(|r| r.message_id == cand.message_id)
                {
                    album_rows.push(cand.clone());
                }
            }
            album_rows.sort_by_key(|r| r.message_id);

            let mut primary = album_rows.first().cloned().unwrap_or_else(|| msg.clone());

            // Caption in Telegram albums can live on any item (usually the first)
            if primary.text.as_deref().is_none_or(|t| t.trim().is_empty())
                && let Some(with_text) = album_rows
                    .iter()
                    .find(|r| r.text.as_deref().is_some_and(|t| !t.trim().is_empty()))
            {
                primary.text = with_text.text.clone();
                primary.entities = with_text.entities.clone();
            }

            let mut album_file_ids = Vec::new();
            if opts.allow_album_collage {
                for r in &album_rows {
                    if let Some(fid) = r.file_id.as_ref()
                        && !album_file_ids.contains(fid)
                    {
                        album_file_ids.push(fid.clone());
                    }
                }
            }
            // Only treat as a collage when 2+ media items exist
            if album_file_ids.len() < 2 {
                album_file_ids.clear();
            }

            out.push(BubbleSource {
                primary,
                album_file_ids,
                quoted_override: None,
            });
        } else {
            out.push(BubbleSource {
                primary: msg.clone(),
                album_file_ids: Vec::new(),
                quoted_override: None,
            });
        }
    }

    if let Some(first) = out.first_mut() {
        first.quoted_override = opts.first_quote_override.clone();
    }

    out
}

/// Batch DB queries and concurrently hydrate avatars, custom emojis, role badges, Forum topics,
/// special cards, and media/albums across all bubbles in a single parallel wave.
async fn hydrate_bubbles(
    bot: &AppBot,
    state: &AppState,
    items: &[ArchivedMessage],
    opts: HydrateOptions,
) -> Vec<QuoteBubbleInput> {
    if items.is_empty() {
        return Vec::new();
    }

    let pool = state.db.pool();
    let sources = collapse_album_sources(pool, items, &opts).await;
    if sources.is_empty() {
        return Vec::new();
    }

    // 1. Parse entities & special cards once per bubble source
    let parsed_entities: Vec<Vec<QuoteEntity>> = sources
        .iter()
        .map(|src| {
            src.primary
                .entities
                .as_ref()
                .and_then(|v| serde_json::from_value::<Vec<QuoteEntity>>(v.clone()).ok())
                .unwrap_or_default()
        })
        .collect();

    let parsed_specials: Vec<Option<QuoteSpecialCard>> = sources
        .iter()
        .map(|src| {
            src.primary
                .special_payload
                .as_ref()
                .and_then(|v| serde_json::from_value::<QuoteSpecialCard>(v.clone()).ok())
        })
        .collect();

    // 2. Batch-fetch reply parent messages (1 DB round-trip per chat)
    let mut reply_parents: HashMap<(i64, i32), ArchivedMessage> = HashMap::new();
    if opts.include_reply {
        let mut by_chat: HashMap<i64, Vec<i32>> = HashMap::new();
        for src in &sources {
            if let Some(pid) = effective_reply_parent(&src.primary) {
                by_chat.entry(src.primary.chat_id).or_default().push(pid);
            }
        }
        for (cid, mut pids) in by_chat {
            pids.sort_unstable();
            pids.dedup();
            if let Ok(rows) = archive::get_messages_by_ids(pool, cid, &pids).await {
                for r in rows {
                    reply_parents.insert((r.chat_id, r.message_id), r);
                }
            }
        }
    }

    // 2b. Batch-fetch Forum topic titles (1 DB round-trip per chat)
    let mut topic_names: HashMap<(i64, i32), String> = HashMap::new();
    if opts.show_topic_badge {
        let mut by_chat: HashMap<i64, Vec<i32>> = HashMap::new();
        for src in &sources {
            if src.primary.chat_id < 0
                && src.primary.is_topic_message
                && let Some(tid) = src.primary.message_thread_id
            {
                by_chat.entry(src.primary.chat_id).or_default().push(tid);
            }
        }
        for (cid, mut tids) in by_chat {
            tids.sort_unstable();
            tids.dedup();
            if let Ok(map) = archive::get_forum_topics_map(pool, cid, &tids).await {
                for (tid, name) in map {
                    topic_names.insert((cid, tid), name);
                }
            }
        }
    }

    // 3. Batch-fetch all referenced users (items + reply parents) in 1 DB query
    let mut user_ids: Vec<i64> = Vec::new();
    for src in &sources {
        if src.primary.forward_origin.is_none()
            && let Some(uid) = src.primary.user_id
        {
            user_ids.push(uid);
        }
    }
    for parent in reply_parents.values() {
        if parent.forward_origin.is_none()
            && let Some(uid) = parent.user_id
        {
            user_ids.push(uid);
        }
    }
    user_ids.sort_unstable();
    user_ids.dedup();
    let users_map = archive::get_users_map(pool, &user_ids)
        .await
        .unwrap_or_default();

    let identities: Vec<(i64, String, Option<i64>)> = sources
        .iter()
        .map(|src| resolve_sender_identity_cached(&users_map, &src.primary))
        .collect();

    let avatar_uids: Vec<i64> = identities
        .iter()
        .filter_map(|(_, _, uid)| *uid)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    let role_targets: Vec<(i64, i64)> = if opts.show_role_badge {
        sources
            .iter()
            .filter(|src| src.primary.chat_id < 0 && src.primary.forward_origin.is_none())
            .filter_map(|src| src.primary.user_id.map(|uid| (src.primary.chat_id, uid)))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect()
    } else {
        Vec::new()
    };

    let mut all_cemoji_ids: HashSet<String> = parsed_entities
        .iter()
        .flat_map(|list| list.iter())
        .filter_map(|ent| match &ent.kind {
            QuoteEntityKind::CustomEmoji(id) => Some(id.clone()),
            _ => None,
        })
        .collect();
    for src in &sources {
        if let Some((_, ref frag)) = src.quoted_override {
            for ent in &frag.entities {
                if let QuoteEntityKind::CustomEmoji(id) = &ent.kind {
                    all_cemoji_ids.insert(id.clone());
                }
            }
        }
    }

    // Collect single media, album items, and VideoNote circular thumbnails (unless /q t text-only)
    let mut media_file_id_set: HashSet<String> = HashSet::new();
    if !opts.text_only {
        for (src, spec) in sources.iter().zip(&parsed_specials) {
            for fid in &src.album_file_ids {
                media_file_id_set.insert(fid.clone());
            }
            let is_video_note = matches!(spec, Some(QuoteSpecialCard::VideoNote { .. }))
                || src.primary.media_type == "video_note";
            if src.album_file_ids.is_empty()
                && (opts.include_media || is_video_note)
                && src.primary.media_type != "text"
                && let Some(fid) = src.primary.file_id.as_ref()
            {
                media_file_id_set.insert(fid.clone());
            }
        }
    }
    let media_file_ids: Vec<String> = media_file_id_set.into_iter().collect();

    // 4. Run all 4 network/cache hydration waves concurrently
    let avatars_fut = async {
        let fetched: Vec<(i64, Option<Arc<RgbaImage>>)> = stream::iter(avatar_uids)
            .map(|uid| async move { (uid, fetch_user_avatar(bot, state, uid).await) })
            .buffer_unordered(8)
            .collect()
            .await;
        let mut map = HashMap::with_capacity(fetched.len());
        for (uid, img) in fetched {
            if let Some(img) = img {
                map.insert(uid, img);
            }
        }
        map
    };

    let roles_fut = async {
        let fetched: Vec<((i64, i64), Option<String>)> =
            stream::iter(role_targets)
                .map(|(cid, uid)| async move {
                    ((cid, uid), resolve_role_badge(bot, pool, cid, uid).await)
                })
                .buffer_unordered(8)
                .collect()
                .await;
        let mut map = HashMap::with_capacity(fetched.len());
        for (k, badge) in fetched {
            if let Some(badge) = badge {
                map.insert(k, badge);
            }
        }
        map
    };

    let cemojis_fut = fetch_custom_emojis_batch(bot, state, all_cemoji_ids);

    let media_fut = async {
        let fetched: Vec<(String, Option<Arc<RgbaImage>>)> = stream::iter(media_file_ids)
            .map(|fid| async move {
                let img = match download_file_bytes(bot, &fid).await {
                    Some(b) => decode_rgba_bounded_async(b).await.map(Arc::new),
                    None => None,
                };
                (fid, img)
            })
            .buffer_unordered(6)
            .collect()
            .await;
        let mut map = HashMap::with_capacity(fetched.len());
        for (fid, img) in fetched {
            if let Some(img) = img {
                map.insert(fid, img);
            }
        }
        map
    };

    let (avatars_map, roles_map, cemojis_map, media_map) =
        tokio::join!(avatars_fut, roles_fut, cemojis_fut, media_fut);

    // 5. Assemble bubbles in original message order
    let mut bubbles = Vec::with_capacity(sources.len());
    for (((src, mut entities), mut special), (sender_id, sender_name, avatar_uid)) in sources
        .into_iter()
        .zip(parsed_entities)
        .zip(parsed_specials)
        .zip(identities)
    {
        let msg = &src.primary;
        let role_badge = if opts.show_role_badge && msg.chat_id < 0 && msg.forward_origin.is_none()
        {
            msg.user_id
                .and_then(|uid| roles_map.get(&(msg.chat_id, uid)).cloned())
        } else {
            None
        };

        let topic_name = if opts.show_topic_badge && msg.chat_id < 0 && msg.is_topic_message {
            msg.message_thread_id
                .and_then(|tid| topic_names.get(&(msg.chat_id, tid)).cloned())
        } else {
            None
        };

        let avatar_rgba = avatar_uid.and_then(|uid| avatars_map.get(&uid).cloned());

        let reply = if opts.include_reply {
            effective_reply_parent(msg)
                .and_then(|pid| reply_parents.get(&(msg.chat_id, pid)))
                .map(|parent| {
                    let (pid, pname, _) = resolve_sender_identity_cached(&users_map, parent);
                    let snippet = parent
                        .text
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| media_placeholder_label(&parent.media_type).to_owned());
                    QuoteReplyPreview {
                        author_id: pid,
                        author_name: pname,
                        snippet,
                    }
                })
        } else {
            None
        };

        let album_media: Vec<Arc<RgbaImage>> = if !opts.text_only && !src.album_file_ids.is_empty()
        {
            src.album_file_ids
                .iter()
                .filter_map(|fid| media_map.get(fid).cloned())
                .collect()
        } else {
            Vec::new()
        };

        let is_video_note = matches!(special, Some(QuoteSpecialCard::VideoNote { .. }))
            || msg.media_type == "video_note";
        let media_rgba = if !opts.text_only
            && album_media.len() < 2
            && (opts.include_media || is_video_note)
            && msg.media_type != "text"
        {
            msg.file_id
                .as_deref()
                .and_then(|fid| media_map.get(fid).cloned())
        } else {
            None
        };

        // For `/q t` (text-only), suppress special card when plain text exists
        if opts.text_only && msg.text.as_deref().is_some_and(|t| !t.trim().is_empty()) {
            special = None;
        }

        let mut quoted_fragment = None;
        let mut text = match msg.text.as_deref() {
            Some(t) if !t.trim().is_empty() => t.to_owned(),
            _ if !album_media.is_empty() || media_rgba.is_some() || special.is_some() => {
                String::new()
            }
            _ => media_placeholder_label(&msg.media_type).to_owned(),
        };

        // Apply Telegram highlighted partial quote (`Message.quote()`)
        if let Some((mode, frag)) = src.quoted_override {
            match mode {
                PartialQuoteMode::Framed => {
                    quoted_fragment = Some(frag);
                    text.clear();
                    entities.clear();
                }
                PartialQuoteMode::Plain => {
                    text = frag.text;
                    entities = frag.entities;
                }
                PartialQuoteMode::Off => {}
            }
        }

        let mut custom_emojis = HashMap::new();
        for ent in &entities {
            if let QuoteEntityKind::CustomEmoji(id) = &ent.kind
                && let Some(img) = cemojis_map.get(id)
            {
                custom_emojis.insert(id.clone(), Arc::clone(img));
            }
        }
        if let Some(ref frag) = quoted_fragment {
            for ent in &frag.entities {
                if let QuoteEntityKind::CustomEmoji(id) = &ent.kind
                    && let Some(img) = cemojis_map.get(id)
                {
                    custom_emojis.insert(id.clone(), Arc::clone(img));
                }
            }
        }

        bubbles.push(QuoteBubbleInput {
            sender_id,
            sender_name,
            role_badge,
            topic_name,
            avatar_rgba,
            text,
            entities,
            quoted_fragment,
            reply,
            media_rgba,
            album_media,
            special,
            custom_emojis,
        });
    }

    bubbles
}

fn resolve_sender_identity_cached(
    users_map: &HashMap<i64, UserRow>,
    msg: &ArchivedMessage,
) -> (i64, String, Option<i64>) {
    if let Some(fwd) = msg.forward_origin.as_ref()
        && let Some(name) = fwd.get("sender_name").and_then(|v| v.as_str())
    {
        let fid = fwd
            .get("sender_id")
            .and_then(|v| v.as_i64())
            .unwrap_or_else(|| {
                name.bytes().fold(17i64, |acc, b| {
                    acc.wrapping_mul(31).wrapping_add(i64::from(b))
                })
            });
        let avatar_uid = fwd.get("avatar_user_id").and_then(|v| v.as_i64());
        return (fid, name.to_owned(), avatar_uid);
    }

    if let Some(uid) = msg.user_id {
        if let Some(u) = users_map.get(&uid) {
            return (uid, u.display_name(), Some(uid));
        }
        let fallback = msg
            .sender_name_cache
            .clone()
            .unwrap_or_else(|| format!("User {uid}"));
        return (uid, fallback, Some(uid));
    }

    let cid = msg.sender_chat_id.unwrap_or(msg.chat_id);
    let name = msg
        .sender_name_cache
        .clone()
        .unwrap_or_else(|| "Канал".to_owned());
    (cid, name, None)
}

async fn fetch_user_avatar(bot: &AppBot, state: &AppState, user_id: i64) -> Option<Arc<RgbaImage>> {
    let key = user_id.to_string();
    match state
        .assets
        .lookup_cached_image("avatars", &key, Some(AVATAR_CACHE_MAX_EDGE))
        .await
    {
        CachedImageLookup::Hit(img) => return Some(img),
        CachedImageLookup::NegativeHit => return None,
        CachedImageLookup::Miss => {}
    }

    let uid = u64::try_from(user_id).ok()?;
    let Ok(photos) = bot.get_user_profile_photos(UserId(uid)).limit(1).await else {
        return None;
    };
    let Some(sizes) = photos.photos.first() else {
        // User has no profile photo: negative-cache in RAM so we skip repeated Telegram calls
        state.assets.put_negative_ram("avatars", &key).await;
        return None;
    };
    let Some(chosen) = sizes
        .iter()
        .find(|p| p.width >= 160)
        .or_else(|| sizes.last())
    else {
        state.assets.put_negative_ram("avatars", &key).await;
        return None;
    };
    let bytes = download_file_bytes(bot, &chosen.file.id.0).await?;
    state
        .assets
        .put_cached_raw_image("avatars", &key, bytes, Some(AVATAR_CACHE_MAX_EDGE))
        .await
}

async fn fetch_custom_emojis_batch(
    bot: &AppBot,
    state: &AppState,
    ids: HashSet<String>,
) -> HashMap<String, Arc<RgbaImage>> {
    if ids.is_empty() {
        return HashMap::new();
    }

    let mut out = HashMap::with_capacity(ids.len());
    let mut missing = Vec::new();
    for id in ids {
        match state
            .assets
            .lookup_cached_image("cemoji", &id, Some(CEMOJI_CACHE_MAX_EDGE))
            .await
        {
            CachedImageLookup::Hit(img) => {
                out.insert(id, img);
            }
            CachedImageLookup::NegativeHit => {}
            CachedImageLookup::Miss => missing.push(CustomEmojiId(id)),
        }
    }

    if !missing.is_empty() {
        // Telegram limits getCustomEmojiStickers to 200 IDs per call
        for chunk in missing.chunks(200) {
            match bot.get_custom_emoji_stickers(chunk.to_vec()).await {
                Ok(stickers) => {
                    let targets: Vec<(String, String)> = stickers
                        .into_iter()
                        .filter_map(|st| {
                            let cid = st.custom_emoji_id()?.0.clone();
                            let fid = if st.is_animated() || st.is_video() {
                                st.thumbnail.as_ref().map(|t| t.file.id.0.clone())
                            } else {
                                Some(st.file.id.0.clone())
                            }?;
                            Some((cid, fid))
                        })
                        .collect();

                    let downloaded: Vec<(String, Option<Arc<RgbaImage>>)> = stream::iter(targets)
                        .map(|(cid, fid)| async move {
                            let img = match download_file_bytes(bot, &fid).await {
                                Some(bytes) => {
                                    state
                                        .assets
                                        .put_cached_raw_image(
                                            "cemoji",
                                            &cid,
                                            bytes,
                                            Some(CEMOJI_CACHE_MAX_EDGE),
                                        )
                                        .await
                                }
                                None => None,
                            };
                            (cid, img)
                        })
                        .buffer_unordered(8)
                        .collect()
                        .await;

                    for (cid, img) in downloaded {
                        if let Some(img) = img {
                            out.insert(cid, img);
                        }
                    }
                }
                Err(err) => {
                    debug!(error = %err, "failed to fetch custom emoji stickers");
                }
            }
        }
    }

    out
}

pub fn message_to_archived(msg: &Message) -> ArchivedMessage {
    let (media_type, file_id, file_unique_id) = extract_media_info(msg);
    let text = msg.text().or_else(|| msg.caption()).map(str::to_owned);
    let entities = extract_quote_entities(msg);
    let entities_json = if entities.is_empty() {
        None
    } else {
        serde_json::to_value(&entities).ok()
    };
    let forward_origin = extract_forward_json(msg);
    let sender_name = msg
        .from
        .as_ref()
        .map(|u| match &u.last_name {
            Some(l) if !l.trim().is_empty() => format!("{} {}", u.first_name, l),
            _ => u.first_name.clone(),
        })
        .or_else(|| {
            msg.sender_chat
                .as_ref()
                .and_then(|c| c.title().map(str::to_owned))
        });

    let media_group_id = msg.media_group_id().map(|g| g.0.clone());
    let special_payload = extract_special_card(msg).and_then(|c| serde_json::to_value(c).ok());

    ArchivedMessage {
        id: 0,
        chat_id: msg.chat.id.0,
        message_id: msg.id.0,
        message_thread_id: msg.thread_id.map(|t| t.0.0),
        user_id: msg.from.as_ref().map(|u| u.id.0 as i64),
        sender_chat_id: msg.sender_chat.as_ref().map(|c| c.id.0),
        sender_name_cache: sender_name,
        reply_to_message_id: msg.reply_to_message().map(|r| r.id.0),
        forward_origin,
        text,
        entities: entities_json,
        media_type: media_type.to_owned(),
        file_id,
        file_unique_id,
        media_group_id,
        special_payload,
        is_topic_message: msg.is_topic_message,
        created_at: msg.date,
    }
}

pub fn extract_forward_json(msg: &Message) -> Option<serde_json::Value> {
    let origin = msg.forward_origin()?;
    let val = match origin {
        MessageOrigin::User { sender_user, .. } => {
            let name = match &sender_user.last_name {
                Some(l) if !l.trim().is_empty() => format!("{} {}", sender_user.first_name, l),
                _ => sender_user.first_name.clone(),
            };
            serde_json::json!({
                "kind": "user",
                "sender_id": sender_user.id.0 as i64,
                "avatar_user_id": sender_user.id.0 as i64,
                "sender_name": name,
            })
        }
        MessageOrigin::HiddenUser {
            sender_user_name, ..
        } => {
            serde_json::json!({
                "kind": "hidden_user",
                "sender_name": sender_user_name,
            })
        }
        MessageOrigin::Chat {
            sender_chat,
            author_signature,
            ..
        } => {
            let name = author_signature
                .clone()
                .or_else(|| sender_chat.title().map(str::to_owned))
                .unwrap_or_else(|| "Чат".to_owned());
            serde_json::json!({
                "kind": "chat",
                "sender_id": sender_chat.id.0,
                "sender_name": name,
            })
        }
        MessageOrigin::Channel {
            chat,
            author_signature,
            ..
        } => {
            let name = chat
                .title()
                .map(str::to_owned)
                .or_else(|| author_signature.clone())
                .unwrap_or_else(|| "Канал".to_owned());
            serde_json::json!({
                "kind": "channel",
                "sender_id": chat.id.0,
                "sender_name": name,
            })
        }
    };
    Some(val)
}

fn media_placeholder_label(media_type: &str) -> &'static str {
    match media_type {
        "photo" => "[Фото]",
        "video" => "[Видео]",
        "animation" => "[GIF]",
        "sticker" => "[Стикер]",
        "voice" => "[Голосовое сообщение]",
        "video_note" => "[Кружочек]",
        "audio" => "[Аудио]",
        "document" => "[Файл]",
        "poll" => "[Опрос]",
        "contact" => "[Контакт]",
        "location" => "[Геолокация]",
        "venue" => "[Место]",
        "giveaway" => "[Розыгрыш]",
        "story" => "[История]",
        "service" => "[Событие]",
        _ => "[Сообщение]",
    }
}

fn parse_pack_name_arg(raw: &str) -> Option<String> {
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

fn sanitize_import_pack_title(
    source_title: &str,
    chat_title: &str,
    pack_index: i32,
    bot_username: &str,
) -> String {
    let cleaned: String = source_title
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.is_empty() {
        return build_default_pack_title(chat_title, pack_index, bot_username);
    }
    cleaned.chars().take(MAX_PACK_TITLE_CHARS).collect()
}

fn make_pack_name(chat_id: i64, index: i64, bot_username: &str) -> String {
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

fn build_default_pack_title(chat_title: &str, pack_index: i32, bot_username: &str) -> String {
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

    let long_suffix = format!(" — цитаты #{pack_index} (@{bot_username})");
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

fn sanitize_custom_pack_title(raw: &str) -> Result<String, String> {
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

fn parse_rename_args(rest: &str) -> (Option<i32>, &str) {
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

fn is_emoji_grapheme(g: &str) -> bool {
    if g.is_ascii() {
        return false;
    }
    g.chars().any(|c| {
        let cp = c as u32;
        matches!(
            cp,
            0x203C
                | 0x2049
                | 0x20E3
                | 0x2122
                | 0x2139
                | 0x2194..=0x21AA
                | 0x2300..=0x23FF
                | 0x24C2
                | 0x25AA..=0x25AB
                | 0x25B6
                | 0x25C0
                | 0x25FB..=0x25FE
                | 0x2600..=0x27BF
                | 0x2934..=0x2935
                | 0x2B05..=0x2B07
                | 0x2B1B..=0x2B1C
                | 0x2B50
                | 0x2B55
                | 0x3030
                | 0x303D
                | 0x3297
                | 0x3299
                | 0x1F000..=0x1FAFF
        )
    })
}

fn is_caption_empty_or_emoji_only(caption: Option<&str>) -> bool {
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

fn extract_emoji_list(args: &str, source_emoji: Option<&str>, fallback: &str) -> Vec<String> {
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
    use super::*;

    #[test]
    fn builds_valid_telegram_sticker_pack_names() {
        let name = make_pack_name(-1001234567890, 1, "slovobot_pro_bot");
        assert!(name.len() <= 64);
        assert!(name.starts_with("g1001234567890_p1_by_"));
        assert!(!name.contains('-'));
        assert!(!name.contains("__"));
    }

    #[test]
    fn default_pack_title_never_exceeds_64_chars() {
        let title = build_default_pack_title(
            "Очень длинное название группы с разными словами и цифрами 2026 года",
            12,
            "super_long_slovobot_pro_bot",
        );
        assert!(!title.is_empty());
        assert!(
            title.chars().count() <= 64,
            "pack title length {} exceeded 64: {title}",
            title.chars().count()
        );
    }

    #[test]
    fn extracts_valid_emoji_list_and_rejects_plain_text() {
        let list = extract_emoji_list("🔥 тест 😂👨‍👩‍👧‍👦 🇷🇺 🔥", Some("👍🏽"), "💜");
        assert_eq!(list, vec!["🔥", "😂", "👨‍👩‍👧‍👦", "🇷🇺", "👍🏽"]);

        let fallback = extract_emoji_list("просто текст без эмодзи", None, "🗿");
        assert_eq!(fallback, vec!["🗿"]);

        // Cap at 20 emojis
        let many = "😀😁😂🤣😃😄😅😆😉😊😋😎😍😘🥰😗😙😚☺🙂🤗🤩🤔🤨😐";
        assert_eq!(extract_emoji_list(many, None, "💜").len(), 20);
    }

    #[test]
    fn parses_rename_args_and_validates_title_length() {
        assert_eq!(
            parse_rename_args("#2 Лучшие перлы"),
            (Some(2), "Лучшие перлы")
        );
        assert_eq!(
            parse_rename_args("2026 цитаты чата"),
            (None, "2026 цитаты чата")
        );
        assert!(sanitize_custom_pack_title("   ").is_err());
        assert!(sanitize_custom_pack_title(&"А".repeat(65)).is_err());
        assert_eq!(
            sanitize_custom_pack_title("  Перлы\nчата  ").unwrap(),
            "Перлы чата"
        );
    }

    #[test]
    fn detects_emoji_only_captions() {
        assert!(is_caption_empty_or_emoji_only(None));
        assert!(is_caption_empty_or_emoji_only(Some("   ")));
        assert!(is_caption_empty_or_emoji_only(Some("😂🔥")));
        assert!(!is_caption_empty_or_emoji_only(Some("😂 смешно")));
    }

    #[test]
    fn parses_sticker_pack_links_and_short_names() {
        assert_eq!(
            parse_pack_name_arg("https://t.me/addstickers/MyPack_by_slovobot"),
            Some("MyPack_by_slovobot".to_owned())
        );
        assert_eq!(
            parse_pack_name_arg("t.me/addstickers/QuotLy_123?start=1"),
            Some("QuotLy_123".to_owned())
        );
        assert_eq!(
            parse_pack_name_arg("g100123_p1_by_testbot"),
            Some("g100123_p1_by_testbot".to_owned())
        );
        assert_eq!(parse_pack_name_arg("https://t.me/addemoji/CustomSet"), None);
        assert_eq!(parse_pack_name_arg("123invalid"), None);
        assert_eq!(parse_pack_name_arg(""), None);
    }

    #[test]
    fn parses_qtop_filters_and_formats_russian_usage_counts() {
        assert_eq!(parse_qtop_filter(""), StickerTopFilter::All);
        assert_eq!(parse_qtop_filter("7d"), StickerTopFilter::Days7);
        assert_eq!(parse_qtop_filter("неделя"), StickerTopFilter::Days7);
        assert_eq!(parse_qtop_filter("30d"), StickerTopFilter::Days30);
        assert_eq!(parse_qtop_filter("pack"), StickerTopFilter::ChatPacks);
        assert_eq!(parse_qtop_filter("packs"), StickerTopFilter::Packs);

        assert_eq!(format_ru_uses(1), "1 раз");
        assert_eq!(format_ru_uses(2), "2 раза");
        assert_eq!(format_ru_uses(4), "4 раза");
        assert_eq!(format_ru_uses(5), "5 раз");
        assert_eq!(format_ru_uses(12), "12 раз");
        assert_eq!(format_ru_uses(23), "23 раза");
    }

    #[test]
    fn sanitizes_imported_pack_titles() {
        let t = sanitize_import_pack_title("  Перлы\nиз QuotLy  ", "Чат", 2, "mybot");
        assert_eq!(t, "Перлы из QuotLy");
        let long = sanitize_import_pack_title(&"Б".repeat(80), "Чат", 1, "mybot");
        assert_eq!(long.chars().count(), 64);
        let fallback = sanitize_import_pack_title("   ", "Чат", 1, "mybot");
        assert!(fallback.contains("Чат"));
    }
}
