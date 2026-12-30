//! Контекстные inline-кнопки для стикеров `/q` (`qt:v`, `qt:t`).
//! На нативном macOS Telegram кнопки под самим стикером сразу не видны, поэтому
//! бот отправляет стикер и отдельное текстовое сообщение с кнопками в ответ на него.
//! Callbackdata кнопок панели несут id исходного стикера
//! (`qt:<sticker_msg_id>:v|t|done`), а legacy-кнопки прямо на стикере
//! (`qt:v`, `qt:t`) продолжают работать. Голосование участников за
//! сохранение цитаты в стикерпак группы (`5` голосов или `1` клик админа).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures_util::stream::{self, StreamExt};
use image::RgbaImage;

use moka::sync::Cache as SyncCache;
use serde::{Deserialize, Serialize};
use teloxide::payloads::{AnswerCallbackQuerySetters, EditMessageReplyMarkupSetters};
use teloxide::prelude::*;
use teloxide::types::{ChatId, InlineKeyboardButton, InlineKeyboardMarkup, MessageId, ThreadId};
use tokio::sync::Mutex;
use tracing::warn;

use crate::bot::avatar::{fetch_user_active_emoji_status_id, fetch_user_avatar};
use crate::bot::telegram::{
    CONTENT_AUTO_CLEANUP_SECS, append_delete_button, extract_delete_owner, is_chat_admin_cached,
    is_group_chat, lookup_command_owner, record_bot_message_owner, record_bot_message_trigger,
    record_bot_reply_group, schedule_linked_message_cleanup, send_ephemeral_html_keep_parent,
    send_png_photo_with_markup, send_webp_sticker, send_webp_sticker_with_markup,
};
use crate::bot::{AppBot, AppState};
use crate::db::archive::{self, ArchivedMessage};
use crate::db::quotes;
use crate::error::AppResult;
use crate::features::text::escape_html;
use crate::render::{
    QuoteBubbleStyle, QuoteLayoutPreset, QuoteOutputFormat, QuoteRenderJob, QuoteStatusEmoji,
};

use super::overflow::{
    QuoteSeriesChunk, build_series_chunks_bubbles, peek_pending_quote_overflow,
    put_back_pending_quote_overflow, take_pending_quote_overflow,
};
use super::pack_helpers::{PACK_OWNER_NOTICE, private_start_pack_keyboard};
use super::packs::{PendingPackCreation, store_pending_pack};
use super::render::{
    HydrateOptions, collect_twemoji_texts, fetch_custom_emojis_batch, hydrate_bubbles,
};

pub(super) const PACK_VOTE_THRESHOLD: i64 = 5;
const MAX_REGULAR_STICKERS_PER_PACK: i32 = 120;
const QUOTE_CONTEXT_TTL_SECS: i64 = 24 * 3600;
const QUOTE_ACTION_COOLDOWN_SECS: u64 = 10;
const QUOTE_CONTROLS_TEXT: &str = "👇 Действия с цитатой";

fn quote_action_cooldown_cache() -> &'static SyncCache<(i64, i32, u8), ()> {
    static CACHE: OnceLock<SyncCache<(i64, i32, u8), ()>> = OnceLock::new();
    CACHE.get_or_init(|| {
        SyncCache::builder()
            .max_capacity(2_048)
            .time_to_live(Duration::from_secs(QUOTE_ACTION_COOLDOWN_SECS))
            .build()
    })
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct StoredQuoteContext {
    pub message_ids: Vec<i32>,
    #[serde(default)]
    pub fallback_bubbles: Vec<StoredFallbackBubble>,
    pub include_reply: bool,
    pub include_media: bool,
    pub text_only: bool,
    pub smart_crop: bool,
    pub show_role_badge: bool,
    pub show_topic_badge: bool,
    pub style: String,
    pub backdrop: String,
    pub sticker_emoji: String,
    pub is_group: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_message_id: Option<i32>,
    #[serde(default = "default_true")]
    pub show_avatar: bool,
    #[serde(default)]
    pub layout_v2: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub series_chunks: Vec<super::overflow::QuoteSeriesChunk>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct StoredFallbackBubble {
    pub sender_id: i64,
    pub sender_name: String,
    pub text: String,
    /// Владелец аватарки и emoji-статуса для восстановления на fallback-пути.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_user_id: Option<i64>,
}

pub(super) fn group_quote_keyboard(
    votes: i64,
    saved: bool,
    series_len: usize,
) -> InlineKeyboardMarkup {
    let n = series_len.max(1);
    let pack_btn = if saved {
        if n > 1 {
            InlineKeyboardButton::callback(format!("✅ Серия в паке ({n} шт.)"), "qt:done")
        } else {
            InlineKeyboardButton::callback("✅ В паке", "qt:done")
        }
    } else if n > 1 {
        InlineKeyboardButton::callback(
            format!("📌 Серию в пак ({n} шт.) ({votes}/{PACK_VOTE_THRESHOLD})"),
            "qt:v",
        )
    } else {
        InlineKeyboardButton::callback(format!("📌 В пак ({votes}/{PACK_VOTE_THRESHOLD})"), "qt:v")
    };
    InlineKeyboardMarkup::new(vec![vec![pack_btn]])
}

pub(super) fn dm_quote_keyboard() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::callback(
        "✨ Стиль",
        "qt:t",
    )]])
}

/// Клавиатура панели-сообщения, отправляемого в ответ на стикер. Callbackdata
/// несут id исходного стикера (`qt:<sticker_msg_id>:<action>`), чтобы колбэк
/// надежно связывался именно с исходным стикером, а не с панелью кнопок.
pub(super) fn quote_controls_keyboard(
    sticker_msg_id: i32,
    votes: i64,
    saved: bool,
    is_group: bool,
    series_len: usize,
) -> InlineKeyboardMarkup {
    let n = series_len.max(1);
    let prefix = format!("qt:{sticker_msg_id}:");
    let pack_btn = if saved {
        if n > 1 {
            InlineKeyboardButton::callback(
                format!("✅ Серия в паке ({n} шт.)"),
                format!("{prefix}done"),
            )
        } else {
            InlineKeyboardButton::callback("✅ В паке", format!("{prefix}done"))
        }
    } else if n > 1 {
        InlineKeyboardButton::callback(
            format!("📌 Серию в пак ({n} шт.) ({votes}/{PACK_VOTE_THRESHOLD})"),
            format!("{prefix}v"),
        )
    } else {
        InlineKeyboardButton::callback(
            format!("📌 В пак ({votes}/{PACK_VOTE_THRESHOLD})"),
            format!("{prefix}v"),
        )
    };
    let buttons = if is_group {
        vec![pack_btn]
    } else {
        vec![InlineKeyboardButton::callback(
            "✨ Стиль",
            format!("{prefix}t"),
        )]
    };
    InlineKeyboardMarkup::new(vec![buttons])
}

/// Пересобирает клавиатуру в том же формате, в котором кнопки были отправлены:
/// legacy-кнопки на стикере используют `qt:<action>`, панель — `qt:<id>:<action>`.
#[allow(clippy::too_many_arguments)]
fn quote_keyboard_for(
    state: &AppState,
    chat_id: ChatId,
    panel_msg: &Message,
    sticker_msg_id: i32,
    legacy: bool,
    is_group: bool,
    votes: i64,
    saved: bool,
    series_len: usize,
) -> InlineKeyboardMarkup {
    if legacy {
        if is_group {
            group_quote_keyboard(votes, saved, series_len)
        } else {
            dm_quote_keyboard()
        }
    } else {
        let kb = quote_controls_keyboard(sticker_msg_id, votes, saved, is_group, series_len);
        if is_group {
            let owner_uid = extract_delete_owner(panel_msg)
                .or_else(|| state.bot_message_owners.get(&(chat_id.0, panel_msg.id.0)))
                .or_else(|| state.bot_message_owners.get(&(chat_id.0, sticker_msg_id)))
                .unwrap_or(0);
            append_delete_button(kb, owner_uid, Some(sticker_msg_id))
        } else {
            kb
        }
    }
}

/// Отправляет стикер `/q` и отдельное текстовое сообщение с кнопками, отвечающее
/// на стикер. На нативном macOS Telegram кнопки под самим стикером сразу не видны,
/// поэтому панель вынесена в reply-сообщение; контекст и автоочистка привязаны
/// к id стикера, а кнопки панели ссылаются на него через callback data.
///
/// `command_msg_id`: id исходного сообщения с командой `/q` (в отличие от
/// `reply_to`, которое может указывать на цитируемое сообщение). В групповом чате
/// стикер, панель кнопок и сама команда связываются в единую цепочку автоочистки.
#[allow(clippy::too_many_arguments)]
pub(super) async fn send_quote_sticker_with_controls(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<MessageId>,
    bytes: Vec<u8>,
    ctx: &StoredQuoteContext,
    source_message_id: Option<i32>,
    command_msg_id: Option<MessageId>,
) -> AppResult<()> {
    let sent = send_webp_sticker(bot, &state.metrics, chat_id, thread_id, reply_to, bytes).await?;
    let mut ctx_saved = false;
    match serde_json::to_value(ctx) {
        Ok(payload) => {
            if let Err(err) = quotes::save_quote_sticker_context(
                state.db.pool(),
                chat_id.0,
                sent.id.0,
                source_message_id,
                thread_id.map(|t| i64::from(t.0.0)),
                &payload,
                QUOTE_CONTEXT_TTL_SECS,
            )
            .await
            {
                warn!(chat_id = chat_id.0, error = %err, "failed saving quote sticker context");
            } else {
                ctx_saved = true;
            }
        }
        Err(err) => {
            warn!(chat_id = chat_id.0, error = %err, "failed serializing quote sticker context");
        }
    }
    let effective_trigger =
        command_msg_id.or_else(|| ctx.command_message_id.filter(|&id| id > 0).map(MessageId));
    let owner_uid = if ctx.is_group {
        lookup_command_owner(state, chat_id, effective_trigger)
    } else {
        None
    };
    if ctx.is_group {
        record_bot_message_owner(state, chat_id, sent.id, owner_uid);
        record_bot_message_trigger(state, chat_id, sent.id, effective_trigger);
    }
    let controls = if ctx_saved {
        let kb = quote_controls_keyboard(
            sent.id.0,
            0,
            false,
            ctx.is_group,
            ctx.series_chunks.len().max(1),
        );
        let kb = if ctx.is_group {
            append_delete_button(kb, owner_uid.unwrap_or(0), Some(sent.id.0))
        } else {
            kb
        };
        let panel_text = if ctx.series_chunks.len() > 1 {
            format!("👇 Действия с серией ({} шт.)", ctx.series_chunks.len())
        } else {
            QUOTE_CONTROLS_TEXT.to_owned()
        };
        match super::send_html_kb_message(
            bot,
            &state.metrics,
            chat_id,
            thread_id,
            Some(sent.id),
            &panel_text,
            kb,
        )
        .await
        {
            Ok(controls) => {
                if ctx.is_group {
                    record_bot_message_owner(state, chat_id, controls.id, owner_uid);
                    record_bot_message_trigger(state, chat_id, controls.id, effective_trigger);
                    record_bot_reply_group(state, chat_id, &[sent.id.0, controls.id.0]);
                }
                Some(controls)
            }
            Err(err) => {
                warn!(chat_id = chat_id.0, error = %err, "failed sending quote controls");
                None
            }
        }
    } else {
        None
    };
    if ctx.is_group
        && state
            .chat_settings()
            .auto_cleanup_secs(chat_id.0)
            .await
            .unwrap_or(0)
            > 0
    {
        let ttl = Duration::from_secs(CONTENT_AUTO_CLEANUP_SECS);
        let group_root = effective_trigger.or(Some(sent.id));
        if let Err(err) = schedule_linked_message_cleanup(
            bot,
            state,
            chat_id,
            sent.id,
            ttl,
            effective_trigger,
            group_root,
        )
        .await
        {
            warn!(chat_id = chat_id.0, error = %err, "failed scheduling quote sticker cleanup");
        }
        if let Some(controls) = &controls
            && let Err(err) = schedule_linked_message_cleanup(
                bot,
                state,
                chat_id,
                controls.id,
                ttl,
                effective_trigger,
                group_root,
            )
            .await
        {
            warn!(chat_id = chat_id.0, error = %err, "failed scheduling quote controls cleanup");
        }
    }
    Ok(())
}

/// Отправляет серию из 2..=4 стикеров и одну общую панель действий.
///
/// Первый стикер отвечает на `reply_to`, остальные уходят в тот же тред без reply.
/// Контекст серии сохраняется только под id последнего стикера, панель приходит
/// в ответ на него, а автоочистка покрывает всю серию и панель.
#[allow(clippy::too_many_arguments)]
pub(super) async fn send_quote_series_with_controls(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<MessageId>,
    webp_list: Vec<Vec<u8>>,
    stored_ctx: Option<&StoredQuoteContext>,
    chunks: &[QuoteSeriesChunk],
    source_message_id: Option<i32>,
    command_msg_id: Option<MessageId>,
) -> AppResult<()> {
    let total = webp_list.len();
    let series_len = total.max(1);
    let is_group = stored_ctx.map(|c| c.is_group).unwrap_or(chat_id.0 < 0);
    let group_self_quote = stored_ctx.is_none();
    let effective_trigger = if group_self_quote {
        command_msg_id
    } else {
        let ctx_trigger = stored_ctx
            .and_then(|c| c.command_message_id)
            .filter(|&id| id > 0)
            .map(MessageId);
        command_msg_id.or(ctx_trigger)
    };
    let owner_uid = if is_group {
        lookup_command_owner(state, chat_id, effective_trigger)
    } else {
        None
    };
    let cleanup_scheduled = is_group
        && state
            .chat_settings()
            .auto_cleanup_secs(chat_id.0)
            .await
            .unwrap_or(0)
            > 0;

    let mut payload_ctx = stored_ctx.cloned();
    if let Some(ref mut ctx) = payload_ctx {
        ctx.series_chunks = chunks.to_vec();
    }

    let mut all_ids: Vec<i32> = Vec::with_capacity(series_len);
    let mut panel_id: Option<MessageId> = None;

    for (idx, bytes) in webp_list.into_iter().enumerate() {
        let is_last = idx + 1 == total;
        let target_reply = if idx == 0 { reply_to } else { None };
        let send_result = if group_self_quote && is_last {
            let kb = append_delete_button(
                InlineKeyboardMarkup::default(),
                owner_uid.unwrap_or(0),
                None,
            );
            send_webp_sticker_with_markup(
                bot,
                &state.metrics,
                chat_id,
                thread_id,
                target_reply,
                bytes,
                Some(kb),
            )
            .await
        } else {
            send_webp_sticker(bot, &state.metrics, chat_id, thread_id, target_reply, bytes).await
        };
        let sent = match send_result {
            Ok(sent) => sent,
            Err(err) => {
                for id in &all_ids {
                    let _ = bot.delete_message(chat_id, MessageId(*id)).await;
                }
                return Err(err);
            }
        };
        all_ids.push(sent.id.0);
        if is_group {
            record_bot_message_owner(state, chat_id, sent.id, owner_uid);
            record_bot_message_trigger(state, chat_id, sent.id, effective_trigger);
        }

        if !is_last {
            continue;
        }

        let mut ctx_saved = false;
        if let Some(ctx) = payload_ctx.as_ref() {
            match serde_json::to_value(ctx) {
                Ok(payload) => {
                    if let Err(err) = quotes::save_quote_sticker_context(
                        state.db.pool(),
                        chat_id.0,
                        sent.id.0,
                        source_message_id,
                        thread_id.map(|t| i64::from(t.0.0)),
                        &payload,
                        QUOTE_CONTEXT_TTL_SECS,
                    )
                    .await
                    {
                        warn!(chat_id = chat_id.0, error = %err, "failed saving quote series context");
                    } else {
                        ctx_saved = true;
                    }
                }
                Err(err) => {
                    warn!(chat_id = chat_id.0, error = %err, "failed serializing quote series context");
                }
            }
        }

        if ctx_saved {
            let panel_text = if is_group && series_len > 1 {
                format!("👇 Действия с серией ({series_len} шт.)")
            } else {
                QUOTE_CONTROLS_TEXT.to_owned()
            };
            let mut kb = quote_controls_keyboard(sent.id.0, 0, false, is_group, series_len);
            if is_group {
                kb = append_delete_button(kb, owner_uid.unwrap_or(0), Some(sent.id.0));
            }
            match super::send_html_kb_message(
                bot,
                &state.metrics,
                chat_id,
                thread_id,
                Some(sent.id),
                &panel_text,
                kb,
            )
            .await
            {
                Ok(controls) => {
                    if is_group {
                        record_bot_message_owner(state, chat_id, controls.id, owner_uid);
                        record_bot_message_trigger(state, chat_id, controls.id, effective_trigger);
                    }
                    all_ids.push(controls.id.0);
                    panel_id = Some(controls.id);
                }
                Err(err) => {
                    warn!(chat_id = chat_id.0, error = %err, "failed sending quote series controls");
                }
            }
        }
    }

    if is_group && !all_ids.is_empty() {
        record_bot_reply_group(state, chat_id, &all_ids);
    }
    if cleanup_scheduled && !all_ids.is_empty() {
        let ttl = Duration::from_secs(CONTENT_AUTO_CLEANUP_SECS);
        for id in &all_ids {
            if let Err(err) = schedule_linked_message_cleanup(
                bot,
                state,
                chat_id,
                MessageId(*id),
                ttl,
                effective_trigger,
                effective_trigger.or(panel_id),
            )
            .await
            {
                warn!(chat_id = chat_id.0, error = %err, "failed scheduling quote series cleanup");
            }
        }
    }
    let _ = panel_id;
    Ok(())
}

/// Callback переполнения цитаты: `qt:ov:<img|sp|x>:<token>`.
///
/// Авторизация fail-closed: кнопка обслуживается только автором команды или
/// админом чата, чужие нажатия получают alert и не удаляют кеш.
async fn handle_quote_overflow_callback(
    bot: &AppBot,
    state: &AppState,
    q: &CallbackQuery,
    action: &str,
    token: &str,
) -> AppResult<()> {
    let Some(msg) = q.regular_message() else {
        let _ = bot.answer_callback_query(q.id.clone()).await;
        return Ok(());
    };
    let chat_id = msg.chat.id;
    let thread_id = msg.thread_id;
    let prompt_msg_id = msg.id;

    let Some(peeked) = peek_pending_quote_overflow(token) else {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Кнопка устарела.")
            .show_alert(true)
            .await;
        return Ok(());
    };
    if peeked.chat_id != chat_id.0 {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Кнопка устарела.")
            .show_alert(true)
            .await;
        return Ok(());
    }

    let is_group = is_group_chat(&msg.chat);
    let authorized = if is_group {
        peeked
            .owner_user_id
            .is_some_and(|owner| owner == q.from.id.0 as i64)
            || is_chat_admin_cached(bot, state, chat_id, q.from.id).await
    } else {
        chat_id.0 == q.from.id.0 as i64
    };
    if !authorized {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Эту кнопку может нажать только автор команды или администратор.")
            .show_alert(true)
            .await;
        return Ok(());
    }

    let pending = match take_pending_quote_overflow(token) {
        Some(pending) => pending,
        None => {
            let _ = bot
                .answer_callback_query(q.id.clone())
                .text("Кнопка устарела.")
                .show_alert(true)
                .await;
            return Ok(());
        }
    };

    let group_with_trigger = pending.is_group && chat_id.0 < 0;
    let thread_id = pending.thread_id.or(thread_id);
    let trigger_msg = pending.command_msg_id;
    let owner_uid = if group_with_trigger {
        lookup_command_owner(state, chat_id, trigger_msg)
    } else {
        None
    };
    let reply_target = pending.reply_to;
    let cleanup_scheduled = state
        .chat_settings()
        .auto_cleanup_secs(chat_id.0)
        .await
        .unwrap_or(0)
        > 0;
    let delete_command_after = pending.is_group
        && trigger_msg.is_some()
        && !cleanup_scheduled
        && state
            .chat_settings()
            .delete_trigger_commands(chat_id.0)
            .await
            .unwrap_or(false);

    if action == "img" {
        let Ok(_permit) = state.renderer.try_admit() else {
            put_back_pending_quote_overflow(token.to_owned(), pending);
            let _ = bot
                .answer_callback_query(q.id.clone())
                .text("Рендерер занят, попробуйте через пару секунд.")
                .show_alert(true)
                .await;
            return Ok(());
        };
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Готовлю картинку…")
            .await;
        let twemoji_texts = collect_twemoji_texts(&pending.bubbles);
        let twemoji_map = state
            .assets
            .prefetch_twemojis_for_texts(twemoji_texts)
            .await;
        let job = QuoteRenderJob {
            messages: pending.bubbles.clone(),
            scale: state.cfg.quotes.default_scale.clamp(1.0, 4.0),
            style: pending.style,
            output_format: QuoteOutputFormat::BackdropPhoto {
                backdrop: pending.backdrop,
            },
            show_role_badge: pending.show_role_badge,
            show_topic_badge: pending.show_topic_badge,
            smart_crop: pending.smart_crop,
            show_avatar: pending.show_avatar,
            layout_preset: pending.layout_preset,
            twemoji_map,
        };
        let photo = match state.renderer.render(job).await {
            Ok(photo) => photo,
            Err(err) => {
                put_back_pending_quote_overflow(token.to_owned(), Arc::clone(&pending));
                state.metrics.record_quote_render_failure();
                warn!(target: super::LOG_TARGET, error = %err, "quote overflow photo render failed");
                let _ = send_ephemeral_html_keep_parent(
                    bot,
                    state,
                    chat_id,
                    thread_id,
                    reply_target,
                    "Не удалось сделать картинку. Попробуйте еще раз.",
                )
                .await;
                return Ok(());
            }
        };
        let markup = if group_with_trigger {
            let kb = append_delete_button(
                InlineKeyboardMarkup::default(),
                owner_uid.unwrap_or(0),
                None,
            );
            Some(kb)
        } else {
            None
        };
        let sent = match send_png_photo_with_markup(
            bot,
            &state.metrics,
            chat_id,
            thread_id,
            reply_target,
            photo.bytes,
            markup,
        )
        .await
        {
            Ok(sent) => sent,
            Err(err) => {
                put_back_pending_quote_overflow(token.to_owned(), Arc::clone(&pending));
                warn!(target: super::LOG_TARGET, error = %err, "quote overflow photo send failed");
                let _ = send_ephemeral_html_keep_parent(
                    bot,
                    state,
                    chat_id,
                    thread_id,
                    reply_target,
                    "Не удалось отправить картинку. Попробуйте еще раз.",
                )
                .await;
                return Ok(());
            }
        };
        let _ = super::super::telegram::cancel_message_cleanup(state, chat_id, prompt_msg_id).await;
        let _ = bot.delete_message(chat_id, prompt_msg_id).await;
        if group_with_trigger {
            record_bot_message_owner(state, chat_id, sent.id, owner_uid);
            record_bot_message_trigger(state, chat_id, sent.id, trigger_msg);
        }
        let _ = crate::bot::telegram::schedule_content_message_cleanup(
            bot,
            state,
            chat_id,
            sent.id,
            trigger_msg,
            trigger_msg.or(Some(sent.id)),
        )
        .await;
        if delete_command_after && let Some(cmd) = trigger_msg {
            let _ = bot.delete_message(chat_id, cmd).await;
        }
        return Ok(());
    }

    if action == "sp" {
        let Some(plan) = pending.split_plan.as_ref() else {
            // План разбивки не сохранен: возвращаем pending в кеш, чтобы
            // повторное нажатие той же кнопки не получило устаревший токен.
            put_back_pending_quote_overflow(token.to_owned(), Arc::clone(&pending));
            let _ = bot
                .answer_callback_query(q.id.clone())
                .text("Не удалось разбить цитату на читаемые стикеры.")
                .show_alert(true)
                .await;
            return Ok(());
        };
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Отправляю серию…")
            .await;
        let webp_list = plan.rendered_bytes.clone();
        let chunks = plan.chunks.clone();
        if let Err(err) = send_quote_series_with_controls(
            bot,
            state,
            chat_id,
            thread_id,
            reply_target,
            webp_list,
            pending.stored_ctx.as_ref(),
            &chunks,
            pending.source_message_id,
            trigger_msg,
        )
        .await
        {
            put_back_pending_quote_overflow(token.to_owned(), Arc::clone(&pending));
            warn!(target: super::LOG_TARGET, error = %err, "quote overflow series send failed");
            let _ = send_ephemeral_html_keep_parent(
                bot,
                state,
                chat_id,
                thread_id,
                reply_target,
                "Не удалось отправить серию стикеров. Попробуйте еще раз.",
            )
            .await;
            return Ok(());
        }
        let _ = super::super::telegram::cancel_message_cleanup(state, chat_id, prompt_msg_id).await;
        let _ = bot.delete_message(chat_id, prompt_msg_id).await;
        if delete_command_after && let Some(cmd) = trigger_msg {
            let _ = bot.delete_message(chat_id, cmd).await;
        }
        return Ok(());
    }

    if action == "x" {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Отменено")
            .await;
        let _ = super::super::telegram::cancel_message_cleanup(state, chat_id, prompt_msg_id).await;
        let _ = bot.delete_message(chat_id, prompt_msg_id).await;
        if delete_command_after && let Some(cmd) = trigger_msg {
            let _ = bot.delete_message(chat_id, cmd).await;
        }
        return Ok(());
    }

    put_back_pending_quote_overflow(token.to_owned(), pending);
    let _ = bot.answer_callback_query(q.id.clone()).await;
    Ok(())
}

/// Обрабатывает callback кнопок цитаты: `qt:<sticker_msg_id>:<s|p|v|t|done>` для
/// панели-сообщения и legacy `qt:<s|p|v|t|done>` для старых кнопок на стикере.
pub async fn handle_quote_action_callback(
    bot: &AppBot,
    state: &AppState,
    q: &CallbackQuery,
) -> AppResult<()> {
    let data = q.data.as_deref().unwrap_or("");
    let Some(rest) = data.strip_prefix("qt:") else {
        return Ok(());
    };
    let Some(msg) = q.regular_message() else {
        let _ = bot.answer_callback_query(q.id.clone()).await;
        return Ok(());
    };

    if let Some(spec) = rest.strip_prefix("ov:") {
        let (action, token) = spec.split_once(':').unwrap_or((spec, ""));
        return handle_quote_overflow_callback(bot, state, q, action, token).await;
    }
    if let Some(spec) = rest.strip_prefix("qso:") {
        let (action, token) = spec.split_once(':').unwrap_or((spec, ""));
        return super::pack_stickers::handle_qs_overflow_callback(bot, state, q, action, token)
            .await;
    }

    // Панель-сообщение несет id исходного стикера в callback data:
    // `qt:<sticker_msg_id>:<action>`. Если id нет — это legacy-кнопка прямо на
    // стикере, и целью остается сообщение с кнопками (оно же стикер).
    let (sticker_msg_id, legacy, action) = match rest.rsplit_once(':').and_then(|(id_str, act)| {
        id_str
            .parse::<i32>()
            .ok()
            .filter(|id| *id > 0)
            .map(|id| (id, act))
    }) {
        Some((id, act)) => (id, false, act),
        None => (msg.id.0, true, rest),
    };

    let chat_id = msg.chat.id;
    let ctx_row =
        quotes::get_quote_sticker_context(state.db.pool(), chat_id.0, sticker_msg_id).await?;

    let valid_target = if legacy {
        msg.sticker().is_some()
    } else {
        let reply_ok = match msg.reply_to_message() {
            Some(reply)
                if msg.is_topic_message && msg.thread_id.is_some_and(|t| t.0.0 == reply.id.0) =>
            {
                true
            }
            Some(reply) => reply.id.0 == sticker_msg_id,
            None => true,
        };
        msg.sticker().is_none() && reply_ok && ctx_row.is_some()
    };
    if !valid_target || !matches!(action, "t" | "v" | "done") {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Кнопка цитаты устарела.")
            .await;
        return Ok(());
    }
    let _ = super::super::telegram::cancel_message_cleanup(state, chat_id, msg.id).await;
    let _ =
        super::super::telegram::cancel_message_cleanup(state, chat_id, MessageId(sticker_msg_id))
            .await;

    if action == "done" {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Эта цитата уже сохранена в стикерпак чата.")
            .await;
        return Ok(());
    }

    let thread_id = msg.thread_id;
    let is_group = is_group_chat(&msg.chat);
    let Some(row) = ctx_row else {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Контекст цитаты устарел. Вызовите /q еще раз.")
            .show_alert(true)
            .await;
        let _ = bot
            .edit_message_reply_markup(chat_id, msg.id)
            .reply_markup(InlineKeyboardMarkup::default())
            .await;
        return Ok(());
    };
    let Ok(mut stored) = serde_json::from_value::<StoredQuoteContext>(row.payload_json) else {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Не удалось прочитать контекст цитаты.")
            .show_alert(true)
            .await;
        return Ok(());
    };

    match action {
        "t" => {
            if is_group_chat(&msg.chat) {
                let _ = bot.answer_callback_query(q.id.clone()).await;
                return Ok(());
            }
            let cd_key = (chat_id.0, sticker_msg_id, 3u8);
            let cd_cache = quote_action_cooldown_cache();
            if cd_cache.get(&cd_key).is_some() {
                let _ = bot
                    .answer_callback_query(q.id.clone())
                    .text("Подождите пару секунд перед повторным нажатием.")
                    .await;
                return Ok(());
            }
            let Ok(_permit) = state.renderer.try_admit() else {
                let _ = bot
                    .answer_callback_query(q.id.clone())
                    .text("Рендерер занят, попробуйте через пару секунд.")
                    .await;
                return Ok(());
            };
            cd_cache.insert(cd_key, ());
            let _ = bot.answer_callback_query(q.id.clone()).await;

            stored.style = if stored.style.eq_ignore_ascii_case("classic") {
                "glass".to_owned()
            } else {
                "classic".to_owned()
            };

            let bubbles = rebuild_bubbles(bot, state, chat_id.0, &stored).await?;
            if bubbles.is_empty() {
                send_ephemeral_html_keep_parent(
                    bot,
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    "Исходное сообщение для цитаты больше недоступно в архиве.",
                )
                .await?;
                return Ok(());
            }

            let layout = if stored.layout_v2 {
                QuoteLayoutPreset::default()
            } else {
                QuoteLayoutPreset::Baseline
            };
            if stored.series_chunks.len() > 1 {
                let chunks_per_sticker =
                    build_series_chunks_bubbles(&bubbles, &stored.series_chunks);
                let mut webp_list = Vec::with_capacity(chunks_per_sticker.len());
                for chunk_bubbles in chunks_per_sticker {
                    let twemoji_texts = collect_twemoji_texts(&chunk_bubbles);
                    let twemoji_map = state
                        .assets
                        .prefetch_twemojis_for_texts(twemoji_texts)
                        .await;
                    let job = QuoteRenderJob {
                        messages: chunk_bubbles,
                        scale: state.cfg.quotes.default_scale.clamp(1.0, 4.0),
                        style: QuoteBubbleStyle::from_db(&stored.style),
                        output_format: QuoteOutputFormat::WebpSticker {
                            exact_512_edge: false,
                        },
                        show_role_badge: stored.show_role_badge,
                        show_topic_badge: stored.show_topic_badge,
                        smart_crop: stored.smart_crop,
                        show_avatar: stored.show_avatar,
                        layout_preset: layout,
                        twemoji_map,
                    };
                    let rendered = state.renderer.render(job).await?;
                    webp_list.push(rendered.bytes);
                }
                send_quote_series_with_controls(
                    bot,
                    state,
                    chat_id,
                    thread_id,
                    Some(MessageId(sticker_msg_id)),
                    webp_list,
                    Some(&stored),
                    &stored.series_chunks,
                    row.source_message_id,
                    None,
                )
                .await?;
                return Ok(());
            }

            let twemoji_texts = collect_twemoji_texts(&bubbles);
            let twemoji_map = state
                .assets
                .prefetch_twemojis_for_texts(twemoji_texts)
                .await;
            let job = QuoteRenderJob {
                messages: bubbles,
                scale: state.cfg.quotes.default_scale.clamp(1.0, 4.0),
                style: QuoteBubbleStyle::from_db(&stored.style),
                output_format: QuoteOutputFormat::WebpSticker {
                    exact_512_edge: false,
                },
                show_role_badge: stored.show_role_badge,
                show_topic_badge: stored.show_topic_badge,
                smart_crop: stored.smart_crop,
                show_avatar: stored.show_avatar,
                layout_preset: layout,
                twemoji_map,
            };
            let rendered = state.renderer.render(job).await?;
            send_quote_sticker_with_controls(
                bot,
                state,
                chat_id,
                thread_id,
                Some(MessageId(sticker_msg_id)),
                rendered.bytes,
                &stored,
                row.source_message_id,
                None,
            )
            .await?;
        }
        "v" => {
            if !is_group_chat(&msg.chat) {
                let _ = bot.answer_callback_query(q.id.clone()).await;
                return Ok(());
            }
            if row.saved_to_pack {
                let _ = bot
                    .answer_callback_query(q.id.clone())
                    .text("Эта цитата уже в стикерпаке чата.")
                    .await;
                return Ok(());
            }
            let is_admin = is_chat_admin_cached(bot, state, chat_id, q.from.id).await;
            let series_len = stored.series_chunks.len().max(1);
            let (inserted, votes) = quotes::record_quote_pack_vote(
                state.db.pool(),
                chat_id.0,
                sticker_msg_id,
                q.from.id.0 as i64,
            )
            .await?;
            if inserted {
                state
                    .metrics
                    .bot_quote_pack_votes_total
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }

            if !is_admin && votes < PACK_VOTE_THRESHOLD {
                let toast = if inserted {
                    format!("Голос учтен ({votes}/{PACK_VOTE_THRESHOLD})!")
                } else {
                    format!("Вы уже голосовали ({votes}/{PACK_VOTE_THRESHOLD}).")
                };
                if let Ok(Some((saved_now, votes_now))) =
                    quotes::get_quote_pack_vote_state(state.db.pool(), chat_id.0, sticker_msg_id)
                        .await
                {
                    let _ = bot
                        .edit_message_reply_markup(chat_id, msg.id)
                        .reply_markup(quote_keyboard_for(
                            state,
                            chat_id,
                            msg,
                            sticker_msg_id,
                            legacy,
                            is_group,
                            votes_now,
                            saved_now,
                            series_len,
                        ))
                        .await;
                }
                let _ = bot.answer_callback_query(q.id.clone()).text(toast).await;
                return Ok(());
            }

            if has_live_pack_offer(state, chat_id.0, sticker_msg_id) {
                let has_room = quotes::get_active_pack(state.db.pool(), chat_id.0)
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|p| {
                        p.sticker_count + (series_len as i32) <= MAX_REGULAR_STICKERS_PER_PACK
                    });
                if has_room {
                    active_quote_pack_offers().invalidate(&(chat_id.0, sticker_msg_id));
                } else {
                    let _ = bot
                        .answer_callback_query(q.id.clone())
                        .text("Приглашение создать стикерпак для этой цитаты уже отправлено в чат.")
                        .show_alert(true)
                        .await;
                    return Ok(());
                }
            }

            if !quotes::claim_quote_pack_save(state.db.pool(), chat_id.0, sticker_msg_id).await? {
                let _ = bot
                    .answer_callback_query(q.id.clone())
                    .text("Цитата уже сохраняется в стикерпак.")
                    .await;
                return Ok(());
            }
            // Подтверждаем callback сразу до долгого рендера и сетевых запросов.
            let _ = bot
                .answer_callback_query(q.id.clone())
                .text("Сохраняю цитату в стикерпак…")
                .await;

            let save_res = save_voted_quote_to_pack(
                bot,
                state,
                chat_id,
                row.source_message_id,
                q.from.id.0 as i64,
                &stored,
            )
            .await;

            match save_res {
                Ok(SaveVoteOutcome::Added {
                    pack_title,
                    pack_name,
                    count,
                    series_len: added_len,
                }) => {
                    active_quote_pack_offers().invalidate(&(chat_id.0, sticker_msg_id));
                    let _ = bot
                        .edit_message_reply_markup(chat_id, msg.id)
                        .reply_markup(quote_keyboard_for(
                            state,
                            chat_id,
                            msg,
                            sticker_msg_id,
                            legacy,
                            is_group,
                            votes.max(PACK_VOTE_THRESHOLD),
                            true,
                            series_len,
                        ))
                        .await;
                    let html = if added_len > 1 {
                        format!(
                            "✅ Серия из {added_len} стикеров добавлена в стикерпак <a href=\"https://t.me/addstickers/{}\">{}</a> ({count}/{MAX_REGULAR_STICKERS_PER_PACK}).",
                            escape_html(&pack_name),
                            escape_html(&pack_title),
                        )
                    } else {
                        format!(
                            "✅ Цитата добавлена в стикерпак <a href=\"https://t.me/addstickers/{}\">{}</a> ({count}/{MAX_REGULAR_STICKERS_PER_PACK}).",
                            escape_html(&pack_name),
                            escape_html(&pack_title),
                        )
                    };
                    let _ = send_ephemeral_html_keep_parent(
                        bot,
                        state,
                        chat_id,
                        thread_id,
                        Some(msg.id),
                        &html,
                    )
                    .await;
                }
                Ok(SaveVoteOutcome::NoActivePack { quote }) => {
                    let _ =
                        quotes::unclaim_quote_pack_save(state.db.pool(), chat_id.0, sticker_msg_id)
                            .await;
                    let _ = bot
                        .edit_message_reply_markup(chat_id, msg.id)
                        .reply_markup(quote_keyboard_for(
                            state,
                            chat_id,
                            msg,
                            sticker_msg_id,
                            legacy,
                            is_group,
                            votes,
                            false,
                            series_len,
                        ))
                        .await;
                    offer_pack_for_voted_quote(
                        bot,
                        state,
                        msg,
                        sticker_msg_id,
                        legacy,
                        quote,
                        row.source_message_id,
                        "У чата пока нет стикерпака.",
                    )
                    .await?;
                }
                Ok(SaveVoteOutcome::PackFull {
                    pack_title,
                    free_slots,
                    quote,
                }) => {
                    let _ =
                        quotes::unclaim_quote_pack_save(state.db.pool(), chat_id.0, sticker_msg_id)
                            .await;
                    let need = quote.webp_list.len();
                    let intro = if free_slots > 0 && need > 1 {
                        format!(
                            "В паке «{}» осталось {free_slots} из 120 мест, а для серии нужно {need}. Удалите лишние стикеры через /qd или создайте новый пак под всю серию целиком.",
                            escape_html(&pack_title),
                        )
                    } else {
                        format!("Пак «{}» заполнен (120/120).", escape_html(&pack_title))
                    };
                    let _ = bot
                        .edit_message_reply_markup(chat_id, msg.id)
                        .reply_markup(quote_keyboard_for(
                            state,
                            chat_id,
                            msg,
                            sticker_msg_id,
                            legacy,
                            is_group,
                            votes,
                            false,
                            series_len,
                        ))
                        .await;
                    offer_pack_for_voted_quote(
                        bot,
                        state,
                        msg,
                        sticker_msg_id,
                        legacy,
                        quote,
                        row.source_message_id,
                        &intro,
                    )
                    .await?;
                }
                Ok(SaveVoteOutcome::PartialRollback {
                    pack_title,
                    pack_name,
                }) => {
                    let _ = bot
                        .edit_message_reply_markup(chat_id, msg.id)
                        .reply_markup(quote_keyboard_for(
                            state,
                            chat_id,
                            msg,
                            sticker_msg_id,
                            legacy,
                            is_group,
                            votes.max(PACK_VOTE_THRESHOLD),
                            true,
                            series_len,
                        ))
                        .await;
                    let _ = send_ephemeral_html_keep_parent(
                        bot,
                        state,
                        chat_id,
                        thread_id,
                        Some(msg.id),
                        &format!(
                            "⚠️ Добавление серии в пак завершилось с частичным откатом: в паке могут остаться лишние стикеры. Удалите их вручную через <code>/qd</code>, ответив на стикер.\n\
                             Пак: <a href=\"https://t.me/addstickers/{}\">{}</a>",
                            escape_html(&pack_name),
                            escape_html(&pack_title),
                        ),
                    )
                    .await;
                }
                Err(err) => {
                    let _ =
                        quotes::unclaim_quote_pack_save(state.db.pool(), chat_id.0, sticker_msg_id)
                            .await;
                    let _ = bot
                        .edit_message_reply_markup(chat_id, msg.id)
                        .reply_markup(quote_keyboard_for(
                            state,
                            chat_id,
                            msg,
                            sticker_msg_id,
                            legacy,
                            is_group,
                            votes,
                            false,
                            series_len,
                        ))
                        .await;
                    warn!(chat_id = chat_id.0, error = %err, "failed saving voted quote to pack");
                    send_ephemeral_html_keep_parent(
                        bot,
                        state,
                        chat_id,
                        thread_id,
                        Some(msg.id),
                        "Не удалось добавить стикер в пак. Попробуйте /qs.",
                    )
                    .await?;
                }
            }
        }
        _ => {
            let _ = bot.answer_callback_query(q.id.clone()).await;
        }
    }
    Ok(())
}

struct RenderedVoteQuote {
    webp_list: Vec<Vec<u8>>,
    emoji: String,
    author_user_id: Option<i64>,
}

enum SaveVoteOutcome {
    Added {
        pack_title: String,
        pack_name: String,
        count: i32,
        series_len: usize,
    },
    NoActivePack {
        quote: RenderedVoteQuote,
    },
    PackFull {
        pack_title: String,
        free_slots: i32,
        quote: RenderedVoteQuote,
    },
    PartialRollback {
        pack_title: String,
        pack_name: String,
    },
}

async fn render_voted_quote(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    source_message_id: Option<i32>,
    stored: &StoredQuoteContext,
) -> AppResult<RenderedVoteQuote> {
    let all_bubbles = rebuild_bubbles(bot, state, chat_id.0, stored).await?;
    if all_bubbles.is_empty() {
        return Err(crate::error::AppError::Other(anyhow::anyhow!(
            "quote source message unavailable for pack save"
        )));
    }
    let author_user_id = if all_bubbles.len() == 1 {
        quotes::resolve_single_quote_author_from_db(state.db.pool(), chat_id.0, source_message_id)
            .await
    } else {
        None
    };
    let series_len = stored.series_chunks.len().max(1);
    let chunks_per_sticker = if series_len > 1 {
        build_series_chunks_bubbles(&all_bubbles, &stored.series_chunks)
    } else {
        vec![all_bubbles]
    };
    let layout = if stored.layout_v2 {
        QuoteLayoutPreset::default()
    } else {
        QuoteLayoutPreset::Baseline
    };
    let mut webp_list = Vec::with_capacity(chunks_per_sticker.len());
    for bubbles in chunks_per_sticker {
        let twemoji_texts = collect_twemoji_texts(&bubbles);
        let twemoji_map = state
            .assets
            .prefetch_twemojis_for_texts(twemoji_texts)
            .await;
        let job = QuoteRenderJob {
            messages: bubbles,
            scale: state.cfg.quotes.default_scale.clamp(1.0, 4.0),
            style: QuoteBubbleStyle::from_db(&stored.style),
            output_format: QuoteOutputFormat::WebpSticker {
                exact_512_edge: true,
            },
            show_role_badge: stored.show_role_badge,
            show_topic_badge: stored.show_topic_badge,
            smart_crop: stored.smart_crop,
            show_avatar: stored.show_avatar,
            layout_preset: layout,
            twemoji_map,
        };
        let rendered = state.renderer.render(job).await?;
        webp_list.push(rendered.bytes);
    }
    let emoji = if stored.sticker_emoji.trim().is_empty() {
        "💜".to_owned()
    } else {
        stored.sticker_emoji.clone()
    };
    Ok(RenderedVoteQuote {
        webp_list,
        emoji,
        author_user_id,
    })
}

/// (chat_id, sticker_msg_id) -> токен отправленного приглашения создать пак.
pub(super) fn active_quote_pack_offers() -> &'static SyncCache<(i64, i32), String> {
    static CACHE: OnceLock<SyncCache<(i64, i32), String>> = OnceLock::new();
    CACHE.get_or_init(|| {
        SyncCache::builder()
            .max_capacity(2_048)
            .time_to_live(Duration::from_secs(10 * 60))
            .build()
    })
}

fn has_live_pack_offer(state: &AppState, chat_id: i64, sticker_msg_id: i32) -> bool {
    active_quote_pack_offers()
        .get(&(chat_id, sticker_msg_id))
        .is_some_and(|token| state.pending_pack_creations.contains_key(&token))
}

#[allow(clippy::too_many_arguments)]
async fn offer_pack_for_voted_quote(
    bot: &AppBot,
    state: &AppState,
    msg: &Message,
    sticker_msg_id: i32,
    legacy: bool,
    quote: RenderedVoteQuote,
    source_message_id: Option<i32>,
    intro: &str,
) -> AppResult<()> {
    let chat_id = msg.chat.id;
    let next_idx = quotes::next_pack_index(state.db.pool(), chat_id.0).await?;
    // Повторная проверка: параллельный клик мог уже отправить приглашение.
    if has_live_pack_offer(state, chat_id.0, sticker_msg_id) {
        return Ok(());
    }
    // Запоминаем владельца кнопки удаления, чтобы восстановить ее после создания пака.
    let owner = extract_delete_owner(msg);
    if owner.is_some() {
        record_bot_message_owner(state, chat_id, msg.id, owner);
    }
    let mut webp_list = quote.webp_list;
    let primary_webp = if webp_list.is_empty() {
        Vec::new()
    } else {
        webp_list.remove(0)
    };
    let token = store_pending_pack(
        state,
        PendingPackCreation {
            chat_id: chat_id.0,
            chat_title: msg.chat.title().unwrap_or("Цитаты чата").to_owned(),
            webp_bytes: primary_webp,
            extra_webp_bytes: webp_list,
            emoji_list: vec![quote.emoji],
            source_message_id,
            author_user_id: quote.author_user_id,
            custom_title: None,
            quote_vote_target: Some((sticker_msg_id, msg.id.0)),
            legacy_panel: legacy,
        },
    );
    active_quote_pack_offers().insert((chat_id.0, sticker_msg_id), token.clone());
    let html = format!(
        "{intro} Цитата подготовлена и ждет нового пака.\n\
         Откройте ЛС с @{}, нажмите /start и вернитесь к кнопке ниже.\n\n\
         {PACK_OWNER_NOTICE}",
        escape_html(&state.bot_username),
    );
    let keyboard = private_start_pack_keyboard(
        &state.bot_username,
        format!("➕ Создать стикерпак #{next_idx} и сохранить цитату"),
        &token,
    );
    // Без reply_to: уборка приглашения не должна удалить панель цитаты.
    state.outbound.enqueue_ephemeral_markup_html(
        bot,
        state,
        chat_id,
        msg.thread_id,
        None,
        html,
        keyboard,
    );
    Ok(())
}

pub(super) async fn mark_quote_panel_saved(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    sticker_msg_id: i32,
    panel_msg_id: MessageId,
    legacy: bool,
    series_len: usize,
) {
    let keyboard = if legacy {
        group_quote_keyboard(PACK_VOTE_THRESHOLD, true, series_len)
    } else {
        let owner_uid = state
            .bot_message_owners
            .get(&(chat_id.0, panel_msg_id.0))
            .or_else(|| state.bot_message_owners.get(&(chat_id.0, sticker_msg_id)))
            .unwrap_or(0);
        append_delete_button(
            quote_controls_keyboard(sticker_msg_id, PACK_VOTE_THRESHOLD, true, true, series_len),
            owner_uid,
            Some(sticker_msg_id),
        )
    };
    if let Err(err) = bot
        .edit_message_reply_markup(chat_id, panel_msg_id)
        .reply_markup(keyboard)
        .await
    {
        state.metrics.record_telegram_error(&err);
        warn!(chat_id = chat_id.0, error = %err, "failed marking quote panel as saved");
    }
}

async fn save_voted_quote_to_pack(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    source_message_id: Option<i32>,
    added_by_user_id: i64,
    stored: &StoredQuoteContext,
) -> AppResult<SaveVoteOutcome> {
    let chat_lock = state
        .pack_locks
        .entry(chat_id.0)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone();
    let _pack_guard = chat_lock.lock().await;

    let active = quotes::get_active_pack(state.db.pool(), chat_id.0).await?;
    let quote = render_voted_quote(bot, state, chat_id, source_message_id, stored).await?;
    // Reconcile и проверка свободных мест должны опираться на фактическое число
    // стикеров, реально ушедших в рендер, а не на число чанков из контекста.
    let series_len = quote.webp_list.len().max(1);
    let mut pack = match active {
        None => return Ok(SaveVoteOutcome::NoActivePack { quote }),
        Some(p) => p,
    };

    let needs_reconcile = series_len > 1
        || pack.sticker_count >= MAX_REGULAR_STICKERS_PER_PACK
        || pack.sticker_count + (series_len as i32) > MAX_REGULAR_STICKERS_PER_PACK;
    let mut pre_unique_ids: Option<std::collections::HashSet<String>> = None;
    if needs_reconcile {
        match bot.get_sticker_set(&pack.pack_name).await {
            Ok(set) => {
                pre_unique_ids = Some(
                    set.stickers
                        .iter()
                        .map(|st| st.file.unique_id.0.clone())
                        .collect(),
                );
                pack.sticker_count = set.stickers.len() as i32;
                pack.pack_title = set.title.clone();
                let _ = quotes::sync_pack_state(
                    state.db.pool(),
                    pack.id,
                    pack.sticker_count,
                    Some(&set.title),
                )
                .await;
            }
            Err(err) => {
                state.metrics.record_telegram_error(&err);
            }
        }
    }

    if pack.sticker_count >= MAX_REGULAR_STICKERS_PER_PACK {
        return Ok(SaveVoteOutcome::PackFull {
            pack_title: pack.pack_title,
            free_slots: 0,
            quote,
        });
    }
    if pack.sticker_count + (series_len as i32) > MAX_REGULAR_STICKERS_PER_PACK {
        return Ok(SaveVoteOutcome::PackFull {
            pack_title: pack.pack_title,
            free_slots: MAX_REGULAR_STICKERS_PER_PACK - pack.sticker_count,
            quote,
        });
    }

    let RenderedVoteQuote {
        webp_list,
        emoji,
        author_user_id: quote_author_uid,
    } = quote;
    let total = webp_list.len();

    match super::pack_helpers::add_stickers_atomic_with_rollback(
        bot,
        state,
        &mut pack,
        &webp_list,
        &[emoji],
        pre_unique_ids.as_ref(),
    )
    .await
    {
        super::pack_helpers::AtomicAddOutcome::Added {
            live_count,
            pack_title,
            added_stickers,
        } => {
            let base = live_count - added_stickers.len() as i32;
            for (offset, item) in added_stickers.iter().enumerate() {
                let _ = quotes::record_pack_item(
                    state.db.pool(),
                    pack.id,
                    &item.file.id.0,
                    &item.file.unique_id.0,
                    chat_id.0,
                    source_message_id,
                    added_by_user_id,
                    quote_author_uid,
                    Some(base + offset as i32 + 1),
                )
                .await;
                state.mark_achievement_dirty(chat_id.0, added_by_user_id);
                if let Some(author_uid) = quote_author_uid {
                    state.mark_achievement_dirty(chat_id.0, author_uid);
                }
            }
            Ok(SaveVoteOutcome::Added {
                pack_title,
                pack_name: pack.pack_name,
                count: live_count,
                series_len: total,
            })
        }
        super::pack_helpers::AtomicAddOutcome::Failed {
            err, rolled_back, ..
        } => {
            warn!(
                chat_id = chat_id.0,
                pack = %pack.pack_name,
                error = %err,
                rolled_back = rolled_back,
                "failed adding quote series stickers to pack"
            );
            if !rolled_back {
                return Ok(SaveVoteOutcome::PartialRollback {
                    pack_title: pack.pack_title,
                    pack_name: pack.pack_name,
                });
            }
            Err(crate::error::AppError::Other(anyhow::anyhow!(err)))
        }
    }
}

async fn rebuild_bubbles(
    bot: &AppBot,
    state: &AppState,
    chat_id: i64,
    stored: &StoredQuoteContext,
) -> AppResult<Vec<crate::render::QuoteBubbleInput>> {
    let mut archived: Vec<ArchivedMessage> = Vec::new();
    for &mid in &stored.message_ids {
        if let Some(row) = archive::get_message(state.db.pool(), chat_id, mid).await? {
            if row.text.is_none() && row.file_id.is_none() && row.special_payload.is_none() {
                continue;
            }
            archived.push(row);
        }
    }
    if !archived.is_empty() {
        return Ok(hydrate_bubbles(
            bot,
            state,
            &archived,
            HydrateOptions {
                include_reply: stored.include_reply,
                include_media: stored.include_media,
                text_only: stored.text_only,
                allow_album_collage: !stored.text_only && stored.include_media,
                fetch_albums_from_db: true,
                show_role_badge: stored.show_role_badge,
                show_topic_badge: stored.show_topic_badge,
                first_quote_override: None,
                show_avatar: stored.show_avatar,
            },
        )
        .await);
    }
    // Fallback-путь (сообщений уже нет в архиве): параллельно восстанавливаем
    // аватарки и Premium emoji-статусы сохраненных авторов.
    let avatar_uids: Vec<i64> = stored
        .fallback_bubbles
        .iter()
        .filter_map(|b| b.avatar_user_id)
        .collect::<HashSet<i64>>()
        .into_iter()
        .collect();

    let fetched: Vec<(i64, Option<Arc<RgbaImage>>, Option<String>)> = stream::iter(avatar_uids)
        .map(|uid| async move {
            let (avatar, status_id) = tokio::join!(
                async {
                    if stored.show_avatar {
                        fetch_user_avatar(bot, state, uid).await
                    } else {
                        None
                    }
                },
                fetch_user_active_emoji_status_id(bot, state, uid),
            );
            (uid, avatar, status_id)
        })
        .buffer_unordered(2)
        .collect()
        .await;

    let mut avatars_map: HashMap<i64, Arc<RgbaImage>> = HashMap::new();
    let mut status_ids_map: HashMap<i64, String> = HashMap::new();
    for (uid, avatar, status_id) in fetched {
        if let Some(img) = avatar {
            avatars_map.insert(uid, img);
        }
        if let Some(status_id) = status_id {
            status_ids_map.insert(uid, status_id);
        }
    }

    let mut all_cemoji_ids: HashSet<String> = HashSet::new();
    for status_id in status_ids_map.values() {
        all_cemoji_ids.insert(status_id.clone());
    }
    let cemojis_map = fetch_custom_emojis_batch(bot, state, all_cemoji_ids).await;

    Ok(stored
        .fallback_bubbles
        .iter()
        .map(|b| {
            let avatar_rgba = b
                .avatar_user_id
                .and_then(|uid| avatars_map.get(&uid).cloned());
            let emoji_status = b
                .avatar_user_id
                .and_then(|uid| status_ids_map.get(&uid))
                .and_then(|cid| cemojis_map.get(cid))
                .map(|ce| QuoteStatusEmoji {
                    image: Arc::clone(&ce.image),
                    needs_repainting: ce.needs_repainting,
                });
            crate::render::QuoteBubbleInput {
                sender_id: b.sender_id,
                sender_name: b.sender_name.clone(),
                role_badge: None,
                topic_name: None,
                avatar_rgba,
                emoji_status,
                text: b.text.clone(),
                entities: Vec::new(),
                quoted_fragment: None,
                reply: None,
                media_rgba: None,
                media_kind: crate::render::QuoteMediaKind::Photo,
                album_media: Vec::new(),
                special: None,
                custom_emojis: HashMap::new(),
            }
        })
        .collect())
}
