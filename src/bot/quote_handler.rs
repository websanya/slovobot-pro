use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use image::RgbaImage;
use teloxide::payloads::{AnswerCallbackQuerySetters, EditMessageTextSetters, SendMessageSetters};
use teloxide::prelude::*;
use teloxide::types::{
    CustomEmojiId, InlineKeyboardButton, InlineKeyboardMarkup, InputFile, InputSticker,
    MessageOrigin, ParseMode, StickerFormat, ThreadId,
};
use tokio::task::AbortHandle;
use tracing::{debug, warn};

use crate::bot::AppState;
use crate::bot::commands::parse_quote_flags;
use crate::bot::telegram::{
    download_file_bytes, extract_media_info, extract_quote_entities, is_chat_admin,
    is_message_from_chat_admin, resolve_role_badge, send_html, send_png_document,
    send_webp_sticker,
};
use crate::db::archive::{self, ArchivedMessage};
use crate::db::quotes::{self, QuoteSettings};
use crate::error::AppResult;
use crate::features::stats::effective_reply_parent;
use crate::features::text::escape_html;
use crate::render::assets::decode_rgba_bounded_async;
use crate::render::{
    QuoteBubbleInput, QuoteEntity, QuoteEntityKind, QuoteOutputFormat, QuoteRenderJob,
    QuoteReplyPreview,
};

pub struct PendingForwardBatch {
    pub items: Vec<QuoteBubbleInput>,
    pub first_seen: Instant,
    pub timer: AbortHandle,
    pub last_msg_id: teloxide::types::MessageId,
}

/// Handle `/q` command in group or DM.
pub async fn handle_quote_command(
    bot: &Bot,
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
            "Ответьте командой <code>/q</code> на сообщение, чтобы сделать цитату 💬\n\
             Примеры: <code>/q</code>, <code>/q 3</code>, <code>/q -2</code>, <code>/q r</code>, <code>/q m c</code>, <code>/q p s3</code>"
        };
        send_html(bot, chat_id, thread_id, Some(msg.id), hint).await?;
        return Ok(());
    };

    let settings =
        quotes::get_or_default_settings(state.db.pool(), chat_id.0, state.cfg.quotes.default_scale)
            .await?;
    let flags = parse_quote_flags(args, &settings, state.cfg.quotes.max_messages);

    // Collect target messages: for |count| > 1 fetch from PostgreSQL indefinite archive
    let archived_list = if flags.count == 1 || flags.count == -1 {
        vec![message_to_archived(replied)]
    } else if flags.count > 1 {
        let rows = archive::get_messages_forward(
            state.db.pool(),
            chat_id.0,
            replied.id.0,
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

    let mut bubbles = Vec::with_capacity(archived_list.len());
    for item in &archived_list {
        let bubble = build_bubble_from_archived(
            bot,
            state,
            item,
            flags.include_reply,
            flags.include_media,
            settings.show_role_badge,
        )
        .await;
        bubbles.push(bubble);
    }

    let output_format = if flags.as_png {
        QuoteOutputFormat::PngImage
    } else {
        QuoteOutputFormat::WebpSticker {
            exact_512_edge: false,
        }
    };

    render_and_send_quote(
        bot,
        state,
        chat_id,
        thread_id,
        Some(msg.id),
        bubbles,
        flags.scale,
        output_format,
        settings.show_role_badge,
        flags.smart_crop,
    )
    .await
}

/// Queue a DM forwarded message into a short debounce window so consecutive forwards
/// merge into a single multi-bubble quote sticker!
pub async fn enqueue_dm_forwarded_quote(bot: Bot, state: AppState, msg: &Message) -> AppResult<()> {
    let chat_id = msg.chat.id;
    let user_id = msg
        .from
        .as_ref()
        .map(|u| u.id.0 as i64)
        .unwrap_or(chat_id.0);
    let settings =
        quotes::get_or_default_settings(state.db.pool(), chat_id.0, state.cfg.quotes.default_scale)
            .await?;

    let archived = message_to_archived(msg);
    let bubble = build_bubble_from_archived(
        &bot,
        &state,
        &archived,
        settings.include_reply,
        true, // in DM forwarding, include media automatically if present
        false,
    )
    .await;

    let key = (chat_id.0, user_id);
    let max_msgs = state.cfg.quotes.max_messages;
    let debounce_ms = state.cfg.quotes.dm_forward_debounce_ms;

    let should_flush_now = {
        if let Some(mut entry) = state.dm_forward_batches.get_mut(&key) {
            entry.timer.abort();
            entry.items.push(bubble);
            entry.last_msg_id = msg.id;
            entry.items.len() >= max_msgs || entry.first_seen.elapsed() >= Duration::from_secs(3)
        } else {
            let bot_c = bot.clone();
            let state_c = state.clone();
            let handle = spawn_dm_flush_timer(bot_c, state_c, key, chat_id, debounce_ms);
            state.dm_forward_batches.insert(
                key,
                PendingForwardBatch {
                    items: vec![bubble],
                    first_seen: Instant::now(),
                    timer: handle,
                    last_msg_id: msg.id,
                },
            );
            false
        }
    };

    if should_flush_now {
        flush_dm_batch(&bot, &state, key, chat_id).await;
    } else if let Some(mut entry) = state.dm_forward_batches.get_mut(&key) {
        entry.timer.abort();
        entry.timer = spawn_dm_flush_timer(bot, state.clone(), key, chat_id, debounce_ms);
    }

    Ok(())
}

fn spawn_dm_flush_timer(
    bot: Bot,
    state: AppState,
    key: (i64, i64),
    chat_id: ChatId,
    debounce_ms: u64,
) -> AbortHandle {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(debounce_ms)).await;
        flush_dm_batch(&bot, &state, key, chat_id).await;
    })
    .abort_handle()
}

async fn flush_dm_batch(bot: &Bot, state: &AppState, key: (i64, i64), chat_id: ChatId) {
    let Some((_, batch)) = state.dm_forward_batches.remove(&key) else {
        return;
    };
    if batch.items.is_empty() {
        return;
    }
    let settings =
        quotes::get_or_default_settings(state.db.pool(), chat_id.0, state.cfg.quotes.default_scale)
            .await
            .unwrap_or_else(|_| {
                QuoteSettings::default_for(chat_id.0, state.cfg.quotes.default_scale)
            });

    let output_format = if settings.output_format.eq_ignore_ascii_case("png") {
        QuoteOutputFormat::PngImage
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
        batch.items,
        settings.scale,
        output_format,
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
    bot: &Bot,
    state: &AppState,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<teloxide::types::MessageId>,
    bubbles: Vec<QuoteBubbleInput>,
    scale: f32,
    output_format: QuoteOutputFormat,
    show_role_badge: bool,
    smart_crop: bool,
) -> AppResult<()> {
    let mut texts: Vec<&str> = Vec::new();
    for b in &bubbles {
        texts.push(b.sender_name.as_str());
        texts.push(b.text.as_str());
        if let Some(ref rep) = b.reply {
            texts.push(rep.snippet.as_str());
        }
    }
    let twemoji_map = state.assets.prefetch_twemojis_for_texts(texts).await;

    let started = Instant::now();
    let job = QuoteRenderJob {
        messages: bubbles,
        scale,
        output_format,
        show_role_badge,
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
        QuoteOutputFormat::WebpSticker { .. } => {
            send_webp_sticker(bot, chat_id, thread_id, reply_to, rendered.bytes).await?;
        }
    }
    Ok(())
}

/// Handle `/qs [emoji]` — save a quote sticker or replied message into the group's sticker pack!
pub async fn handle_quote_save(
    bot: &Bot,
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

    let Some(replied) = msg.reply_to_message() else {
        send_html(
            bot,
            chat_id,
            thread_id,
            Some(msg.id),
            "Ответьте командой <code>/qs [эмодзи]</code> на стикер-цитату или сообщение, чтобы сохранить его в стикерпак чата.",
        )
        .await?;
        return Ok(());
    };

    let caller = match msg.from.as_ref() {
        Some(u) => u,
        None => return Ok(()),
    };
    let settings =
        quotes::get_or_default_settings(state.db.pool(), chat_id.0, state.cfg.quotes.default_scale)
            .await?;

    let emoji = args
        .split_whitespace()
        .next()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| settings.sticker_emoji.clone());

    // Obtain 512px-edge static WebP bytes either from replied static sticker/image or by rendering replied message
    let webp_bytes = if let Some(sticker) = replied.sticker() {
        if sticker.is_animated() || sticker.is_video() {
            send_html(
                bot,
                chat_id,
                thread_id,
                Some(msg.id),
                "В стикерпак цитат можно добавлять только статические стикеры или цитаты.",
            )
            .await?;
            return Ok(());
        }
        let Some(raw) = download_file_bytes(bot, &sticker.file.id.0).await else {
            send_html(
                bot,
                chat_id,
                thread_id,
                Some(msg.id),
                "Не удалось скачать стикер.",
            )
            .await?;
            return Ok(());
        };
        let Some(img) = decode_rgba_bounded_async(raw).await else {
            send_html(
                bot,
                chat_id,
                thread_id,
                Some(msg.id),
                "Не удалось декодировать стикер (неподдерживаемый формат или слишком большой размер).",
            )
            .await?;
            return Ok(());
        };
        crate::render::encode::encode_webp_sticker(&img, true)?.0
    } else {
        // Render the replied message directly at strict 512px max edge
        let archived = message_to_archived(replied);
        let bubble = build_bubble_from_archived(
            bot,
            state,
            &archived,
            settings.include_reply,
            settings.include_media,
            settings.show_role_badge,
        )
        .await;
        let texts = [bubble.sender_name.as_str(), bubble.text.as_str()];
        let twemoji_map = state.assets.prefetch_twemojis_for_texts(texts).await;
        let rendered = state
            .renderer
            .render(QuoteRenderJob {
                messages: vec![bubble],
                scale: settings.scale,
                output_format: QuoteOutputFormat::WebpSticker {
                    exact_512_edge: true,
                },
                show_role_badge: settings.show_role_badge,
                smart_crop: settings.smart_crop,
                twemoji_map,
            })
            .await?;
        rendered.bytes
    };

    let active_pack = quotes::get_active_pack(state.db.pool(), chat_id.0).await?;
    let need_new_pack = match &active_pack {
        None => true,
        Some(p) => p.sticker_count >= 120,
    };

    let allow_owner_fallback = state.cfg.telegram.owner_user_id == Some(caller.id.0 as i64)
        || is_message_from_chat_admin(bot, msg).await;
    let owner_candidates = build_owner_candidates(
        caller.id.0 as i64,
        if allow_owner_fallback {
            state.cfg.telegram.owner_user_id
        } else {
            None
        },
    );

    let pack_name_result = if need_new_pack {
        let pack_index = quotes::count_chat_packs(state.db.pool(), chat_id.0).await? + 1;
        let pack_name = make_pack_name(chat_id.0, pack_index, &state.bot_username);
        let chat_title = msg
            .chat
            .title()
            .unwrap_or("Цитаты чата")
            .chars()
            .take(40)
            .collect::<String>();
        let pack_title = format!(
            "{chat_title} — цитаты #{pack_index} (@{})",
            state.bot_username
        );

        let mut created_owner = None;
        let mut last_err = None;
        for uid in &owner_candidates {
            let sticker = InputSticker {
                sticker: InputFile::memory(webp_bytes.clone()).file_name("quote.webp"),
                format: StickerFormat::Static,
                emoji_list: vec![emoji.clone()],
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
                    last_err = Some(err);
                }
            }
        }

        match created_owner {
            Some(owner_uid) => {
                let pack = quotes::create_pack_record(
                    state.db.pool(),
                    chat_id.0,
                    owner_uid,
                    &pack_name,
                    &pack_title,
                )
                .await?;
                if let Ok(set) = bot.get_sticker_set(&pack.pack_name).await
                    && let Some(last) = set.stickers.last()
                {
                    let _ = quotes::record_pack_item(
                        state.db.pool(),
                        pack.id,
                        &last.file.id.0,
                        &last.file.unique_id.0,
                        chat_id.0,
                        Some(replied.id.0),
                        caller.id.0 as i64,
                        false,
                    )
                    .await;
                }
                Ok(pack.pack_name)
            }
            None => Err(last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "unknown stickerpack error".to_owned())),
        }
    } else {
        let pack = active_pack.expect("checked Some");
        let sticker = InputSticker {
            sticker: InputFile::memory(webp_bytes.clone()).file_name("quote.webp"),
            format: StickerFormat::Static,
            emoji_list: vec![emoji.clone()],
            mask_position: None,
            keywords: vec![],
        };
        match bot
            .add_sticker_to_set(UserId(pack.owner_user_id as u64), &pack.pack_name, sticker)
            .await
        {
            Ok(_) => {
                if let Ok(set) = bot.get_sticker_set(&pack.pack_name).await
                    && let Some(last) = set.stickers.last()
                {
                    let _ = quotes::record_pack_item(
                        state.db.pool(),
                        pack.id,
                        &last.file.id.0,
                        &last.file.unique_id.0,
                        chat_id.0,
                        Some(replied.id.0),
                        caller.id.0 as i64,
                        true,
                    )
                    .await;
                }
                Ok(pack.pack_name)
            }
            Err(err) => Err(err.to_string()),
        }
    };

    match pack_name_result {
        Ok(pack_name) => {
            send_html(
                bot,
                chat_id,
                thread_id,
                Some(msg.id),
                &format!(
                    "Стикер сохранен в <a href=\"https://t.me/addstickers/{}\">стикерпак чата</a> {}",
                    escape_html(&pack_name),
                    escape_html(&emoji),
                ),
            )
            .await?;
        }
        Err(err_text) => {
            warn!(error = %err_text, chat_id = chat_id.0, "failed saving sticker to pack");
            let friendly = if err_text.contains("PEER_ID_INVALID")
                || err_text.contains("USER_ID_INVALID")
            {
                format!(
                    "Чтобы создать стикерпак, сначала нажмите /start в личном чате с @{} (требование Telegram).",
                    escape_html(&state.bot_username)
                )
            } else {
                "Не удалось сохранить стикер в пак. Попробуйте еще раз позже.".to_owned()
            };
            send_html(bot, chat_id, thread_id, Some(msg.id), &friendly).await?;
        }
    }

    Ok(())
}

/// Handle `/qd` — delete replied sticker from this chat's stickerpack (admin only in groups).
pub async fn handle_quote_delete(bot: &Bot, state: &AppState, msg: &Message) -> AppResult<()> {
    let chat_id = msg.chat.id;
    let thread_id = msg.thread_id;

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

    let Some(pack_id) = quotes::is_pack_owned_by_chat(state.db.pool(), chat_id.0, set_name).await?
    else {
        send_html(
            bot,
            chat_id,
            thread_id,
            Some(msg.id),
            "Этот стикер не относится к стикерпаку этого чата.",
        )
        .await?;
        return Ok(());
    };

    bot.delete_sticker_from_set(sticker.file.id.0.clone())
        .await?;
    quotes::remove_pack_item(state.db.pool(), pack_id, &sticker.file.unique_id.0).await?;

    send_html(
        bot,
        chat_id,
        thread_id,
        Some(msg.id),
        "Стикер удален из стикерпака чата. 🗑",
    )
    .await?;
    Ok(())
}

/// Interactive `/qsettings` inline keyboard menu.
pub async fn handle_qsettings_command(bot: &Bot, state: &AppState, msg: &Message) -> AppResult<()> {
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
    bot: &Bot,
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
            settings.output_format = if settings.output_format == "webp" {
                "png".to_owned()
            } else {
                "webp".to_owned()
            };
        }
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
    let fmt_label = if s.output_format == "png" {
        "Картинка PNG"
    } else {
        "Стикер WebP"
    };
    let text = "⚙️ <b>Настройки цитат</b>\n\
         Изменения действуют на каждую новую цитату в этом чате.\n\
         Тема пузыря: <i>Темное стекло</i> · Эмодзи: <i>Twemoji + Telegram Custom</i>"
        .to_owned();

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

async fn build_bubble_from_archived(
    bot: &Bot,
    state: &AppState,
    msg: &ArchivedMessage,
    include_reply: bool,
    include_media: bool,
    show_role_badge: bool,
) -> QuoteBubbleInput {
    // Resolve sender identity (respecting forward_origin if forwarded)
    let (sender_id, sender_name, lookup_avatar_uid) = resolve_sender_identity(state, msg).await;

    let role_badge = if show_role_badge && msg.chat_id < 0 && msg.forward_origin.is_none() {
        if let Some(uid) = msg.user_id {
            resolve_role_badge(bot, state.db.pool(), msg.chat_id, uid).await
        } else {
            None
        }
    } else {
        None
    };

    let avatar_rgba = if let Some(uid) = lookup_avatar_uid {
        fetch_user_avatar(bot, state, uid).await
    } else {
        None
    };

    let entities: Vec<QuoteEntity> = msg
        .entities
        .as_ref()
        .and_then(|v| serde_json::from_value::<Vec<QuoteEntity>>(v.clone()).ok())
        .unwrap_or_default();

    // Fetch Telegram custom emoji stickers referenced in entities
    let custom_emojis = fetch_custom_emojis(bot, state, &entities).await;

    // Optional reply preview (/q r), ignoring Telegram Forum's implicit topic pointer
    let reply = if include_reply {
        if let Some(parent_id) = effective_reply_parent(msg) {
            match archive::get_message(state.db.pool(), msg.chat_id, parent_id).await {
                Ok(Some(parent)) => {
                    let (pid, pname, _) = resolve_sender_identity(state, &parent).await;
                    let snippet = parent
                        .text
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| media_placeholder_label(&parent.media_type).to_owned());
                    Some(QuoteReplyPreview {
                        author_id: pid,
                        author_name: pname,
                        snippet,
                    })
                }
                _ => None,
            }
        } else {
            None
        }
    } else {
        None
    };

    // Optional embedded media (/q m)
    let media_rgba = if include_media && msg.media_type != "text" {
        if let Some(ref fid) = msg.file_id {
            match download_file_bytes(bot, fid).await {
                Some(b) => decode_rgba_bounded_async(b).await.map(Arc::new),
                None => None,
            }
        } else {
            None
        }
    } else {
        None
    };

    let text = match msg.text.as_deref() {
        Some(t) if !t.trim().is_empty() => t.to_owned(),
        _ if media_rgba.is_some() => String::new(),
        _ => media_placeholder_label(&msg.media_type).to_owned(),
    };

    QuoteBubbleInput {
        sender_id,
        sender_name,
        role_badge,
        avatar_rgba,
        text,
        entities,
        reply,
        media_rgba,
        custom_emojis,
    }
}

async fn resolve_sender_identity(
    state: &AppState,
    msg: &ArchivedMessage,
) -> (i64, String, Option<i64>) {
    if let Some(fwd) = msg.forward_origin.as_ref()
        && let Some(name) = fwd.get("sender_name").and_then(|v| v.as_str())
    {
        let fid = fwd
            .get("sender_id")
            .and_then(|v| v.as_i64())
            .unwrap_or_else(|| {
                // Deterministic hash of hidden sender name
                name.bytes().fold(17i64, |acc, b| {
                    acc.wrapping_mul(31).wrapping_add(i64::from(b))
                })
            });
        let avatar_uid = fwd.get("avatar_user_id").and_then(|v| v.as_i64());
        return (fid, name.to_owned(), avatar_uid);
    }

    if let Some(uid) = msg.user_id {
        if let Ok(Some(u)) = archive::get_user(state.db.pool(), uid).await {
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

async fn fetch_user_avatar(bot: &Bot, state: &AppState, user_id: i64) -> Option<Arc<RgbaImage>> {
    let key = user_id.to_string();
    if let Some(cached) = state.assets.get_cached_disk_image("avatars", &key).await {
        return Some(cached);
    }
    let uid = u64::try_from(user_id).ok()?;
    let photos = bot
        .get_user_profile_photos(UserId(uid))
        .limit(1)
        .await
        .ok()?;
    let sizes = photos.photos.first()?;
    // Choose a small-medium avatar (160px..320px) for speed
    let chosen = sizes
        .iter()
        .find(|p| p.width >= 160)
        .or_else(|| sizes.last())?;
    let bytes = download_file_bytes(bot, &chosen.file.id.0).await?;
    let img = decode_rgba_bounded_async(bytes).await?;
    Some(
        state
            .assets
            .put_cached_disk_image("avatars", &key, img)
            .await,
    )
}

async fn fetch_custom_emojis(
    bot: &Bot,
    state: &AppState,
    entities: &[QuoteEntity],
) -> HashMap<String, Arc<RgbaImage>> {
    let mut ids = HashSet::new();
    for ent in entities {
        if let QuoteEntityKind::CustomEmoji(id) = &ent.kind {
            ids.insert(id.clone());
        }
    }
    if ids.is_empty() {
        return HashMap::new();
    }

    let mut out = HashMap::new();
    let mut missing = Vec::new();
    for id in ids {
        if let Some(img) = state.assets.get_cached_disk_image("cemoji", &id).await {
            out.insert(id, img);
        } else {
            missing.push(CustomEmojiId(id));
        }
    }

    if !missing.is_empty() {
        match bot.get_custom_emoji_stickers(missing).await {
            Ok(stickers) => {
                for st in stickers {
                    let Some(cid) = st.custom_emoji_id().map(|c| c.0.clone()) else {
                        continue;
                    };
                    let fid = if st.is_animated() || st.is_video() {
                        st.thumbnail.as_ref().map(|t| t.file.id.0.clone())
                    } else {
                        Some(st.file.id.0.clone())
                    };
                    if let Some(fid) = fid
                        && let Some(bytes) = download_file_bytes(bot, &fid).await
                        && let Some(rgba) = decode_rgba_bounded_async(bytes).await
                    {
                        let arc = state
                            .assets
                            .put_cached_disk_image("cemoji", &cid, rgba)
                            .await;
                        out.insert(cid, arc);
                    }
                }
            }
            Err(err) => {
                debug!(error = %err, "failed to fetch custom emoji stickers");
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
        _ => "[Сообщение]",
    }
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

fn build_owner_candidates(caller_uid: i64, fallback_owner: Option<i64>) -> Vec<i64> {
    let mut out = vec![caller_uid];
    if let Some(fb) = fallback_owner
        && fb > 0
        && fb != caller_uid
    {
        out.push(fb);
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
}
