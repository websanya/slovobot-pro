use std::sync::Arc;

use teloxide::prelude::*;
use teloxide::types::{
    InlineKeyboardButton, InlineKeyboardMarkup, InputFile, InputSticker, MessageId, StickerFormat,
    ThreadId,
};
use tokio::sync::Mutex;
use tracing::{debug, warn};

use crate::bot::telegram::{
    is_chat_admin_cached, is_message_from_chat_admin_cached, refresh_interactive_panel_cleanup,
    send_ephemeral_html, send_png_photo_with_markup,
};
use crate::bot::{AppBot, AppState};
use crate::db::quotes;
use crate::error::AppResult;
use crate::features::text::escape_html;
use crate::observability::{StickerPackOp, StickerPackOutcome};
use crate::render::{QuoteLayoutPreset, QuoteOutputFormat, QuoteRenderJob};

use super::overflow::{
    MAX_SPLIT_STICKERS, PendingQsOverflow, format_stickers_word, peek_pending_qs_overflow,
    plan_readable_split, put_back_pending_qs_overflow, store_pending_qs_overflow,
    take_pending_qs_overflow,
};
use super::pack_helpers::{
    PreparedStickerSource, extract_emoji_list, is_owner_unavailable, is_sticker_not_found,
    is_stickerset_full, is_stickerset_invalid, prepare_sticker_source_inspected_with_permit,
    private_start_html, private_start_pack_keyboard, send_deleted_pack_prompt,
    send_owner_unreachable_prompt, send_pack_full_prompt,
};
use super::packs::{
    MAX_REGULAR_STICKERS_PER_PACK, PackCreateError, PendingPackCreation,
    create_next_pack_locked_with_extras, resolve_alternate_pack_owners, store_pending_pack,
};
use super::render::collect_twemoji_texts;

const RECONCILE_STICKER_THRESHOLD: i32 = 118;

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
        send_ephemeral_html(
            bot,
            state,
            chat_id,
            thread_id,
            Some(msg.id),
            "Команда <code>/qs</code> работает только в группах.",
        )
        .await?;
        return Ok(());
    }

    if !is_message_from_chat_admin_cached(bot, state, msg).await {
        send_ephemeral_html(
            bot,
            state,
            chat_id,
            thread_id,
            Some(msg.id),
            "Сохранять стикеры в стикерпак чата могут только администраторы группы.",
        )
        .await?;
        return Ok(());
    }

    let Some(replied) = msg.reply_to_message() else {
        send_ephemeral_html(
            bot,
            state,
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
    let _permit = match state.renderer.try_admit() {
        Ok(p) => p,
        Err(_) => {
            send_ephemeral_html(
                bot,
                state,
                chat_id,
                thread_id,
                Some(msg.id),
                super::render::QUOTE_BUSY,
            )
            .await?;
            return Ok(());
        }
    };
    let (webp_bytes, source_emoji) = match prepare_sticker_source_inspected_with_permit(
        bot, state, chat_id, replied, &settings,
    )
    .await
    {
        Ok(PreparedStickerSource::Ready {
            webp_bytes,
            source_emoji,
        }) => {
            drop(_permit);
            (webp_bytes, source_emoji)
        }
        Ok(PreparedStickerSource::QuoteOverflow {
            squeezed_webp,
            source_emoji,
            bubbles,
            style,
            backdrop,
        }) => {
            let author_uid =
                super::pack_helpers::resolve_pack_quote_author(state, chat_id.0, replied).await;
            let plan = plan_readable_split(
                state,
                &bubbles,
                style,
                settings.show_role_badge,
                settings.show_topic_badge,
                settings.smart_crop,
                true,
                QuoteLayoutPreset::default(),
                true,
            )
            .await;
            drop(_permit);
            let split_webp_chunks = plan.map(|p| p.rendered_bytes);
            let emoji_list =
                extract_emoji_list(args, source_emoji.as_deref(), &settings.sticker_emoji);
            let token = store_pending_qs_overflow(PendingQsOverflow {
                chat_id: chat_id.0,
                thread_id,
                reply_to: Some(msg.id),
                source_message_id: Some(replied.id.0),
                chat_title: msg.chat.title().unwrap_or("Цитаты чата").to_owned(),
                emoji_list,
                author_user_id: author_uid,
                style,
                backdrop,
                bubbles,
                show_role_badge: settings.show_role_badge,
                show_topic_badge: settings.show_topic_badge,
                smart_crop: settings.smart_crop,
                show_avatar: true,
                layout_preset: QuoteLayoutPreset::default(),
                squeezed_webp,
                split_webp_chunks: split_webp_chunks.clone(),
            });
            let mut rows: Vec<Vec<InlineKeyboardButton>> = Vec::new();
            if let Some(chunks) = split_webp_chunks.as_ref() {
                let n = chunks.len();
                let word = format_stickers_word(n);
                rows.push(vec![InlineKeyboardButton::callback(
                    format!("🧩 Разбить в пак на {n} {word}"),
                    qs_overflow_callback("sp", &token),
                )]);
            }
            rows.push(vec![InlineKeyboardButton::callback(
                "📌 Все равно ужать в 1 стикер",
                qs_overflow_callback("one", &token),
            )]);
            rows.push(vec![InlineKeyboardButton::callback(
                "🖼 Просто картинкой в чат",
                qs_overflow_callback("img", &token),
            )]);
            rows.push(vec![InlineKeyboardButton::callback(
                "✖️ Отмена",
                qs_overflow_callback("x", &token),
            )]);
            let html = if split_webp_chunks.is_some() {
                "Цитата не влезает в один читаемый стикер: текст получается слишком мелким.\n\
Выберите действие: разбить цитату на серию стикеров, ужать ее в один стикер или отправить просто картинкой в чат."
            } else {
                "Цитата не влезает в один читаемый стикер: текст получается слишком мелким.\n\
Выберите действие: ужать ее в один стикер или отправить просто картинкой в чат."
            };
            let panel = super::send_html_kb_message(
                bot,
                &state.metrics,
                chat_id,
                thread_id,
                Some(msg.id),
                html,
                InlineKeyboardMarkup::new(rows),
            )
            .await?;
            let _ = refresh_interactive_panel_cleanup(bot, state, chat_id, panel.id)
                .await
                .inspect_err(|err| state.metrics.record_app_error(err));
            return Ok(());
        }
        Err(friendly) => {
            send_ephemeral_html(bot, state, chat_id, thread_id, Some(msg.id), &friendly).await?;
            return Ok(());
        }
    };

    let emoji_list = extract_emoji_list(args, source_emoji.as_deref(), &settings.sticker_emoji);
    let chat_title = msg.chat.title().unwrap_or("Цитаты чата").to_owned();
    let quote_author_uid =
        super::pack_helpers::resolve_pack_quote_author(state, chat_id.0, replied).await;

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
                    extra_webp_bytes: Vec::new(),
                    emoji_list,
                    source_message_id: Some(replied.id.0),
                    author_user_id: quote_author_uid,
                    custom_title: None,
                    quote_vote_target: None,
                    legacy_panel: false,
                },
            );
            drop(_pack_guard);
            send_owner_unreachable_prompt(
                bot,
                state,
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
            match bot
                .get_sticker_set(&pack.pack_name)
                .await
                .inspect_err(|err| state.metrics.record_telegram_error(err))
            {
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
                    state
                        .metrics
                        .record_sticker_pack_op(StickerPackOp::Add, StickerPackOutcome::Error);
                    let _ = quotes::mark_pack_deleted(state.db.pool(), pack.id).await;
                    let next_idx = quotes::next_pack_index(state.db.pool(), chat_id.0).await?;
                    let token = store_pending_pack(
                        state,
                        PendingPackCreation {
                            chat_id: chat_id.0,
                            chat_title,
                            webp_bytes,
                            extra_webp_bytes: Vec::new(),
                            emoji_list,
                            source_message_id: Some(replied.id.0),
                            author_user_id: quote_author_uid,
                            custom_title: None,
                            quote_vote_target: None,
                            legacy_panel: false,
                        },
                    );
                    drop(_pack_guard);
                    send_deleted_pack_prompt(
                        bot,
                        state,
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
                    debug!(
                        target: super::LOG_TARGET,
                        error = %err,
                        pack_name = %pack.pack_name,
                        "getStickerSet reconcile failed; proceeding"
                    );
                }
            }
        }

        if pack.sticker_count >= MAX_REGULAR_STICKERS_PER_PACK {
            state
                .metrics
                .record_sticker_pack_op(StickerPackOp::Add, StickerPackOutcome::PackFull);
            let next_idx = quotes::next_pack_index(state.db.pool(), chat_id.0).await?;
            let token = store_pending_pack(
                state,
                PendingPackCreation {
                    chat_id: chat_id.0,
                    chat_title,
                    webp_bytes,
                    extra_webp_bytes: Vec::new(),
                    emoji_list,
                    source_message_id: Some(replied.id.0),
                    author_user_id: quote_author_uid,
                    custom_title: None,
                    quote_vote_target: None,
                    legacy_panel: false,
                },
            );
            drop(_pack_guard);
            send_pack_full_prompt(
                bot,
                state,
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
                state
                    .metrics
                    .record_sticker_pack_op(StickerPackOp::Add, StickerPackOutcome::Ok);
                let mut live_count = pack.sticker_count + 1;
                if let Ok(set) = bot
                    .get_sticker_set(&pack.pack_name)
                    .await
                    .inspect_err(|err| state.metrics.record_telegram_error(err))
                {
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
                        let saver_uid = caller_uid.unwrap_or(0) as i64;
                        let _ = quotes::record_pack_item(
                            state.db.pool(),
                            pack.id,
                            &last.file.id.0,
                            &last.file.unique_id.0,
                            chat_id.0,
                            Some(replied.id.0),
                            saver_uid,
                            quote_author_uid,
                            Some(live_count),
                        )
                        .await;
                        state.mark_achievement_dirty(chat_id.0, saver_uid);
                        if let Some(aid) = quote_author_uid {
                            state.mark_achievement_dirty(chat_id.0, aid);
                        }
                    }
                } else {
                    let _ =
                        quotes::sync_pack_state(state.db.pool(), pack.id, live_count, None).await;
                }
                drop(_pack_guard);
                let emoji_preview = emoji_list.join("");
                send_ephemeral_html(
                    bot,
                    state,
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
                state.metrics.record_telegram_error(&err);
                let err_str = err.to_string();
                if is_stickerset_full(&err_str) {
                    state
                        .metrics
                        .record_sticker_pack_op(StickerPackOp::Add, StickerPackOutcome::PackFull);
                    let live_count = match bot
                        .get_sticker_set(&pack.pack_name)
                        .await
                        .inspect_err(|err| state.metrics.record_telegram_error(err))
                    {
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
                            extra_webp_bytes: Vec::new(),
                            emoji_list,
                            source_message_id: Some(replied.id.0),
                            author_user_id: quote_author_uid,
                            custom_title: None,
                            quote_vote_target: None,
                            legacy_panel: false,
                        },
                    );
                    drop(_pack_guard);
                    send_pack_full_prompt(
                        bot,
                        state,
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
                    match bot
                        .get_sticker_set(&pack.pack_name)
                        .await
                        .inspect_err(|err| state.metrics.record_telegram_error(err))
                    {
                        Err(e) if is_stickerset_invalid(&e.to_string()) => {
                            state.metrics.record_sticker_pack_op(
                                StickerPackOp::Add,
                                StickerPackOutcome::Error,
                            );
                            let _ = quotes::mark_pack_deleted(state.db.pool(), pack.id).await;
                            let next_idx =
                                quotes::next_pack_index(state.db.pool(), chat_id.0).await?;
                            let token = store_pending_pack(
                                state,
                                PendingPackCreation {
                                    chat_id: chat_id.0,
                                    chat_title,
                                    webp_bytes,
                                    extra_webp_bytes: Vec::new(),
                                    emoji_list,
                                    source_message_id: Some(replied.id.0),
                                    author_user_id: quote_author_uid,
                                    custom_title: None,
                                    quote_vote_target: None,
                                    legacy_panel: false,
                                },
                            );
                            drop(_pack_guard);
                            send_deleted_pack_prompt(
                                bot,
                                state,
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
                                state,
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
                                    .inspect_err(|err| state.metrics.record_telegram_error(err))
                                    .is_ok()
                                {
                                    state.metrics.record_sticker_pack_op(
                                        StickerPackOp::Add,
                                        StickerPackOutcome::Ok,
                                    );
                                    let _ = quotes::update_pack_owner(
                                        state.db.pool(),
                                        pack.id,
                                        alt_uid,
                                    )
                                    .await;
                                    let mut live_count = pack.sticker_count + 1;
                                    if let Ok(set) = bot
                                        .get_sticker_set(&pack.pack_name)
                                        .await
                                        .inspect_err(|err| state.metrics.record_telegram_error(err))
                                    {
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
                                            let saver_uid = caller_uid.unwrap_or(0) as i64;
                                            let _ = quotes::record_pack_item(
                                                state.db.pool(),
                                                pack.id,
                                                &last.file.id.0,
                                                &last.file.unique_id.0,
                                                chat_id.0,
                                                Some(replied.id.0),
                                                saver_uid,
                                                quote_author_uid,
                                                Some(live_count),
                                            )
                                            .await;
                                            state.mark_achievement_dirty(chat_id.0, saver_uid);
                                            if let Some(aid) = quote_author_uid {
                                                state.mark_achievement_dirty(chat_id.0, aid);
                                            }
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
                                    send_ephemeral_html(
                                        bot,
                                        state,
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

                            state.metrics.record_sticker_pack_op(
                                StickerPackOp::Add,
                                StickerPackOutcome::NeedsStart,
                            );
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
                                    extra_webp_bytes: Vec::new(),
                                    emoji_list,
                                    source_message_id: Some(replied.id.0),
                                    author_user_id: quote_author_uid,
                                    custom_title: None,
                                    quote_vote_target: None,
                                    legacy_panel: false,
                                },
                            );
                            drop(_pack_guard);
                            send_owner_unreachable_prompt(
                                bot,
                                state,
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
                state
                    .metrics
                    .record_sticker_pack_op(StickerPackOp::Add, StickerPackOutcome::Error);
                warn!(
                    target: super::LOG_TARGET,
                    error = %err_str,
                    chat_id = chat_id.0,
                    pack_name = %pack.pack_name,
                    "addStickerToSet failed"
                );
                drop(_pack_guard);
                send_ephemeral_html(
                    bot,
                    state,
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
    let created = create_next_pack_locked_with_extras(
        bot,
        state,
        chat_id,
        &chat_title,
        None,
        caller_uid,
        &webp_bytes,
        &[],
        &emoji_list,
        Some(replied.id.0),
        quote_author_uid,
    )
    .await;

    match created {
        Ok(pack) => {
            drop(_pack_guard);
            let emoji_preview = emoji_list.join("");
            send_ephemeral_html(
                bot,
                state,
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
        Err(err @ (PackCreateError::AnonymousNeedsButton | PackCreateError::NeedsPrivateStart)) => {
            let next_idx = quotes::next_pack_index(state.db.pool(), chat_id.0).await?;
            let token = store_pending_pack(
                state,
                PendingPackCreation {
                    chat_id: chat_id.0,
                    chat_title,
                    webp_bytes,
                    extra_webp_bytes: Vec::new(),
                    emoji_list,
                    source_message_id: Some(replied.id.0),
                    author_user_id: quote_author_uid,
                    custom_title: None,
                    quote_vote_target: None,
                    legacy_panel: false,
                },
            );
            drop(_pack_guard);
            let anonymous = matches!(err, PackCreateError::AnonymousNeedsButton);
            state.outbound.enqueue_ephemeral_markup_html(
                bot,
                state,
                chat_id,
                thread_id,
                Some(msg.id),
                private_start_html(&state.bot_username, anonymous),
                private_start_pack_keyboard(
                    &state.bot_username,
                    format!("➕ Создать стикерпак #{next_idx} и сохранить"),
                    &token,
                ),
            );
        }
        Err(PackCreateError::Upstream(err_text)) => {
            warn!(
                target: super::LOG_TARGET,
                error = %err_text,
                chat_id = chat_id.0,
                "createNewStickerSet failed"
            );
            drop(_pack_guard);
            send_ephemeral_html(
                bot,
                state,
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

/// Callback data для кнопок серии: гарантированно не длиннее 64 байт.
fn qs_overflow_callback(action: &str, token: &str) -> String {
    let head = format!("qt:qso:{action}:");
    let budget = 64usize.saturating_sub(head.len());
    let mut trimmed = String::new();
    for c in token.chars() {
        if trimmed.len() + c.len_utf8() > budget {
            break;
        }
        trimmed.push(c);
    }
    format!("{head}{trimmed}")
}

async fn answer_qs_overflow_alert(bot: &AppBot, state: &AppState, q: &CallbackQuery, text: &str) {
    let _ = bot
        .answer_callback_query(q.id.clone())
        .text(text)
        .show_alert(true)
        .await
        .inspect_err(|err| state.metrics.record_telegram_error(err));
}

async fn delete_qs_overflow_panel(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    msg_id: MessageId,
) {
    let _ = bot
        .delete_message(chat_id, msg_id)
        .await
        .inspect_err(|err| state.metrics.record_telegram_error(err));
}

pub(super) enum SaveStickersOutcome {
    Saved,
    Requeued,
    RetryableFailure,
    PartialRollback,
}

/// Единый путь сохранения серии 1..=4 вебп кадров в активный пак чата.
/// Серию никогда не режем между паками: если мест не хватает, вся серия уходит
/// в новый пак одним PendingPackCreation.
#[allow(clippy::too_many_arguments)]
pub(super) async fn save_stickers_to_pack(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<MessageId>,
    items: &[Vec<u8>],
    emoji_list: &[String],
    chat_title: &str,
    source_message_id: Option<i32>,
    quote_author_uid: Option<i64>,
    caller_uid: Option<u64>,
) -> AppResult<SaveStickersOutcome> {
    let need = items.len().clamp(1, 4);
    let items = &items[..need];
    let primary = &items[0];
    let extras: Vec<Vec<u8>> = items[1..].to_vec();

    let chat_lock = state
        .pack_locks
        .entry(chat_id.0)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone();
    let _pack_guard = chat_lock.lock().await;

    let active_pack = quotes::get_active_pack(state.db.pool(), chat_id.0).await?;
    let Some(mut pack) = active_pack else {
        let created = create_next_pack_locked_with_extras(
            bot,
            state,
            chat_id,
            chat_title,
            None,
            caller_uid,
            primary,
            &extras,
            emoji_list,
            source_message_id,
            quote_author_uid,
        )
        .await;
        match created {
            Ok(new_pack) => {
                drop(_pack_guard);
                let emoji_preview = emoji_list.join("");
                let _ = send_ephemeral_html(
                    bot,
                    state,
                    chat_id,
                    thread_id,
                    reply_to,
                    &format!(
                        "Создан стикерпак чата <a href=\"https://t.me/addstickers/{}\">{}</a> ({}/{MAX_REGULAR_STICKERS_PER_PACK}) {}",
                        escape_html(&new_pack.pack_name),
                        escape_html(&new_pack.pack_title),
                        new_pack.sticker_count,
                        escape_html(&emoji_preview),
                    ),
                )
                .await;
                return Ok(SaveStickersOutcome::Saved);
            }
            Err(
                err @ (PackCreateError::AnonymousNeedsButton | PackCreateError::NeedsPrivateStart),
            ) => {
                let next_idx = quotes::next_pack_index(state.db.pool(), chat_id.0).await?;
                let token = store_pending_pack(
                    state,
                    PendingPackCreation {
                        chat_id: chat_id.0,
                        chat_title: chat_title.to_owned(),
                        webp_bytes: primary.clone(),
                        extra_webp_bytes: extras.clone(),
                        emoji_list: emoji_list.to_vec(),
                        source_message_id,
                        author_user_id: quote_author_uid,
                        custom_title: None,
                        quote_vote_target: None,
                        legacy_panel: false,
                    },
                );
                drop(_pack_guard);
                let anonymous = matches!(err, PackCreateError::AnonymousNeedsButton);
                state.outbound.enqueue_ephemeral_markup_html(
                    bot,
                    state,
                    chat_id,
                    thread_id,
                    reply_to,
                    private_start_html(&state.bot_username, anonymous),
                    private_start_pack_keyboard(
                        &state.bot_username,
                        format!("➕ Создать стикерпак #{next_idx} и сохранить"),
                        &token,
                    ),
                );
                return Ok(SaveStickersOutcome::Requeued);
            }
            Err(PackCreateError::Upstream(err_text)) => {
                warn!(
                    target: super::LOG_TARGET,
                    error = %err_text,
                    chat_id = chat_id.0,
                    "createNewStickerSet failed"
                );
                drop(_pack_guard);
                let _ = send_ephemeral_html(
                    bot,
                    state,
                    chat_id,
                    thread_id,
                    reply_to,
                    "Не удалось создать стикерпак чата. Попробуйте еще раз позже.",
                )
                .await;
                return Ok(SaveStickersOutcome::RetryableFailure);
            }
        }
    };

    if pack.owner_unreachable {
        let next_idx = quotes::next_pack_index(state.db.pool(), chat_id.0).await?;
        let token = store_pending_pack(
            state,
            PendingPackCreation {
                chat_id: chat_id.0,
                chat_title: chat_title.to_owned(),
                webp_bytes: primary.clone(),
                extra_webp_bytes: extras.clone(),
                emoji_list: emoji_list.to_vec(),
                source_message_id,
                author_user_id: quote_author_uid,
                custom_title: None,
                quote_vote_target: None,
                legacy_panel: false,
            },
        );
        drop(_pack_guard);
        send_owner_unreachable_prompt(
            bot, state, chat_id, thread_id, reply_to, &pack, next_idx, &token,
        )
        .await?;
        return Ok(SaveStickersOutcome::Requeued);
    }

    // Сверяем живой счет Telegram у предела или когда серии может не хватить мест
    let mut pre_unique_ids: Option<std::collections::HashSet<String>> = None;
    if need > 1
        || pack.sticker_count >= RECONCILE_STICKER_THRESHOLD
        || pack.sticker_count + need as i32 > MAX_REGULAR_STICKERS_PER_PACK
    {
        match bot
            .get_sticker_set(&pack.pack_name)
            .await
            .inspect_err(|err| state.metrics.record_telegram_error(err))
        {
            Ok(set) => {
                let live_count = set.stickers.len() as i32;
                pre_unique_ids = Some(
                    set.stickers
                        .iter()
                        .map(|s| s.file.unique_id.0.clone())
                        .collect(),
                );
                let _ =
                    quotes::sync_pack_state(state.db.pool(), pack.id, live_count, Some(&set.title))
                        .await;
                pack.sticker_count = live_count;
                pack.pack_title = set.title;
            }
            Err(err) if is_stickerset_invalid(&err.to_string()) => {
                state
                    .metrics
                    .record_sticker_pack_op(StickerPackOp::Add, StickerPackOutcome::Error);
                let _ = quotes::mark_pack_deleted(state.db.pool(), pack.id).await;
                let next_idx = quotes::next_pack_index(state.db.pool(), chat_id.0).await?;
                let token = store_pending_pack(
                    state,
                    PendingPackCreation {
                        chat_id: chat_id.0,
                        chat_title: chat_title.to_owned(),
                        webp_bytes: primary.clone(),
                        extra_webp_bytes: extras.clone(),
                        emoji_list: emoji_list.to_vec(),
                        source_message_id,
                        author_user_id: quote_author_uid,
                        custom_title: None,
                        quote_vote_target: None,
                        legacy_panel: false,
                    },
                );
                drop(_pack_guard);
                send_deleted_pack_prompt(
                    bot, state, chat_id, thread_id, reply_to, &pack, next_idx, &token,
                )
                .await?;
                return Ok(SaveStickersOutcome::Requeued);
            }
            Err(err) => {
                debug!(
                    target: super::LOG_TARGET,
                    error = %err,
                    pack_name = %pack.pack_name,
                    "getStickerSet reconcile failed; proceeding"
                );
            }
        }
    }

    let free = (MAX_REGULAR_STICKERS_PER_PACK - pack.sticker_count).max(0);
    if pack.sticker_count + need as i32 > MAX_REGULAR_STICKERS_PER_PACK {
        state
            .metrics
            .record_sticker_pack_op(StickerPackOp::Add, StickerPackOutcome::PackFull);
        let next_idx = quotes::next_pack_index(state.db.pool(), chat_id.0).await?;
        let token = store_pending_pack(
            state,
            PendingPackCreation {
                chat_id: chat_id.0,
                chat_title: chat_title.to_owned(),
                webp_bytes: primary.clone(),
                extra_webp_bytes: extras.clone(),
                emoji_list: emoji_list.to_vec(),
                source_message_id,
                author_user_id: quote_author_uid,
                custom_title: None,
                quote_vote_target: None,
                legacy_panel: false,
            },
        );
        drop(_pack_guard);
        if free > 0 && need > 1 {
            let word = format_stickers_word(need);
            let html = format!(
                "📦 В паке #{} свободно {free} из {MAX_REGULAR_STICKERS_PER_PACK} мест, а для серии нужно {need} {word}.\n\
                 Удалите лишние стикеры командой <code>/qd</code> (в ответ на стикер из пака) или создайте стикерпак #{next_idx} кнопкой ниже.",
                pack.pack_index,
            );
            let kb = InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::callback(
                format!("➕ Создать стикерпак #{next_idx}"),
                format!("qpack:new:{token}"),
            )]]);
            state
                .outbound
                .enqueue_ephemeral_markup_html(bot, state, chat_id, thread_id, reply_to, html, kb);
        } else {
            send_pack_full_prompt(
                bot, state, chat_id, thread_id, reply_to, &pack, next_idx, &token,
            )
            .await?;
        }
        return Ok(SaveStickersOutcome::Requeued);
    }

    let add_outcome = super::pack_helpers::add_stickers_atomic_with_rollback(
        bot,
        state,
        &mut pack,
        items,
        emoji_list,
        pre_unique_ids.as_ref(),
    )
    .await;

    let err_str = match add_outcome {
        super::pack_helpers::AtomicAddOutcome::Added {
            live_count,
            pack_title,
            added_stickers,
        } => {
            let saver_uid = caller_uid.unwrap_or(0) as i64;
            let base = live_count - added_stickers.len() as i32;
            for (offset, st) in added_stickers.iter().enumerate() {
                let position = base + offset as i32 + 1;
                let _ = quotes::record_pack_item(
                    state.db.pool(),
                    pack.id,
                    &st.file.id.0,
                    &st.file.unique_id.0,
                    chat_id.0,
                    source_message_id,
                    saver_uid,
                    quote_author_uid,
                    Some(position),
                )
                .await;
            }
            state.mark_achievement_dirty(chat_id.0, saver_uid);
            if let Some(aid) = quote_author_uid {
                state.mark_achievement_dirty(chat_id.0, aid);
            }
            drop(_pack_guard);
            let emoji_preview = emoji_list.join("");
            let added_count = added_stickers.len();
            let head = if added_count > 1 {
                format!("Сохранена серия из {added_count} стикеров")
            } else {
                "Стикер сохранен".to_owned()
            };
            let _ = send_ephemeral_html(
                bot,
                state,
                chat_id,
                thread_id,
                reply_to,
                &format!(
                    "{head} в <a href=\"https://t.me/addstickers/{}\">{}</a> ({live_count}/{MAX_REGULAR_STICKERS_PER_PACK}) {}",
                    escape_html(&pack.pack_name),
                    escape_html(&pack_title),
                    escape_html(&emoji_preview),
                ),
            )
            .await;
            return Ok(SaveStickersOutcome::Saved);
        }
        super::pack_helpers::AtomicAddOutcome::Failed {
            err: e,
            rolled_back,
            live_count,
        } => {
            if let Some(cnt) = live_count {
                pack.sticker_count = cnt;
            }
            if !rolled_back {
                state
                    .metrics
                    .record_sticker_pack_op(StickerPackOp::Add, StickerPackOutcome::Error);
                warn!(
                    target: super::LOG_TARGET,
                    error = %e,
                    chat_id = chat_id.0,
                    pack_name = %pack.pack_name,
                    "addStickersAtomic failed; rollback did not finish completely"
                );
                drop(_pack_guard);
                let _ = send_ephemeral_html(
                    bot,
                    state,
                    chat_id,
                    thread_id,
                    reply_to,
                    "Добавление стикеров в пак завершилось ошибкой, откат частичных стикеров не завершен до конца. Проверьте стикерпак командой <code>/qd</code> и удалите лишние стикеры вручную.",
                )
                .await;
                return Ok(SaveStickersOutcome::PartialRollback);
            }
            e
        }
    };

    if is_stickerset_full(&err_str) {
        state
            .metrics
            .record_sticker_pack_op(StickerPackOp::Add, StickerPackOutcome::PackFull);
        let next_idx = quotes::next_pack_index(state.db.pool(), chat_id.0).await?;
        let token = store_pending_pack(
            state,
            PendingPackCreation {
                chat_id: chat_id.0,
                chat_title: chat_title.to_owned(),
                webp_bytes: primary.clone(),
                extra_webp_bytes: extras.clone(),
                emoji_list: emoji_list.to_vec(),
                source_message_id,
                author_user_id: quote_author_uid,
                custom_title: None,
                quote_vote_target: None,
                legacy_panel: false,
            },
        );
        drop(_pack_guard);
        send_pack_full_prompt(
            bot, state, chat_id, thread_id, reply_to, &pack, next_idx, &token,
        )
        .await?;
        return Ok(SaveStickersOutcome::Requeued);
    }

    if is_stickerset_invalid(&err_str) {
        let _ = quotes::mark_pack_deleted(state.db.pool(), pack.id).await;
        let next_idx = quotes::next_pack_index(state.db.pool(), chat_id.0).await?;
        let token = store_pending_pack(
            state,
            PendingPackCreation {
                chat_id: chat_id.0,
                chat_title: chat_title.to_owned(),
                webp_bytes: primary.clone(),
                extra_webp_bytes: extras.clone(),
                emoji_list: emoji_list.to_vec(),
                source_message_id,
                author_user_id: quote_author_uid,
                custom_title: None,
                quote_vote_target: None,
                legacy_panel: false,
            },
        );
        drop(_pack_guard);
        send_deleted_pack_prompt(
            bot, state, chat_id, thread_id, reply_to, &pack, next_idx, &token,
        )
        .await?;
        return Ok(SaveStickersOutcome::Requeued);
    }

    if is_owner_unavailable(&err_str) {
        let _ = quotes::mark_pack_owner_unreachable(state.db.pool(), pack.id).await;
        let next_idx = quotes::next_pack_index(state.db.pool(), chat_id.0).await?;
        let token = store_pending_pack(
            state,
            PendingPackCreation {
                chat_id: chat_id.0,
                chat_title: chat_title.to_owned(),
                webp_bytes: primary.clone(),
                extra_webp_bytes: extras.clone(),
                emoji_list: emoji_list.to_vec(),
                source_message_id,
                author_user_id: quote_author_uid,
                custom_title: None,
                quote_vote_target: None,
                legacy_panel: false,
            },
        );
        drop(_pack_guard);
        send_owner_unreachable_prompt(
            bot, state, chat_id, thread_id, reply_to, &pack, next_idx, &token,
        )
        .await?;
        return Ok(SaveStickersOutcome::Requeued);
    }

    state
        .metrics
        .record_sticker_pack_op(StickerPackOp::Add, StickerPackOutcome::Error);
    warn!(
        target: super::LOG_TARGET,
        error = %err_str,
        chat_id = chat_id.0,
        pack_name = %pack.pack_name,
        "addStickerToSet failed"
    );
    drop(_pack_guard);
    let _ = send_ephemeral_html(
        bot,
        state,
        chat_id,
        thread_id,
        reply_to,
        "Не удалось добавить стикер в пак. Попробуйте еще раз позже.",
    )
    .await;
    Ok(SaveStickersOutcome::RetryableFailure)
}

/// Обработка кнопок подтверждения серии (qt:qso:*).
pub(super) async fn handle_qs_overflow_callback(
    bot: &AppBot,
    state: &AppState,
    q: &CallbackQuery,
    action: &str,
    token: &str,
) -> AppResult<()> {
    let Some(msg) = q.regular_message() else {
        answer_qs_overflow_alert(bot, state, q, "Кнопка устарела.").await;
        return Ok(());
    };
    let chat_id = msg.chat.id;
    let panel_msg_id = msg.id;

    // Fail closed: сначала сверяем чат из хранилища, потом права администратора,
    // и только потом атомарно забираем серию из хранилища.
    let Some(peeked) = peek_pending_qs_overflow(token) else {
        answer_qs_overflow_alert(bot, state, q, "Кнопка устарела.").await;
        return Ok(());
    };
    if peeked.chat_id != chat_id.0 {
        answer_qs_overflow_alert(bot, state, q, "Кнопка устарела.").await;
        return Ok(());
    }
    if !is_chat_admin_cached(bot, state, chat_id, q.from.id).await {
        answer_qs_overflow_alert(
            bot,
            state,
            q,
            "Сохранять стикеры в стикерпак чата могут только администраторы группы.",
        )
        .await;
        return Ok(());
    }

    let Some(pending) = take_pending_qs_overflow(token) else {
        answer_qs_overflow_alert(bot, state, q, "Кнопка устарела.").await;
        return Ok(());
    };

    match action {
        "x" => {
            delete_qs_overflow_panel(bot, state, chat_id, panel_msg_id).await;
            answer_qs_overflow_alert(bot, state, q, "Отменено").await;
        }
        "img" => {
            let Ok(_permit) = state.renderer.try_admit() else {
                put_back_pending_qs_overflow(token.to_owned(), Arc::clone(&pending));
                answer_qs_overflow_alert(
                    bot,
                    state,
                    q,
                    "Рендерер занят, попробуйте через пару секунд.",
                )
                .await;
                return Ok(());
            };
            let _ = bot
                .answer_callback_query(q.id.clone())
                .text("Готовлю картинку…")
                .await
                .inspect_err(|err| state.metrics.record_telegram_error(err));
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
            let rendered = match state.renderer.render(job).await {
                Ok(r) => r,
                Err(err) => {
                    put_back_pending_qs_overflow(token.to_owned(), Arc::clone(&pending));
                    state.metrics.record_quote_render_failure();
                    warn!(target: super::LOG_TARGET, error = %err, "qs overflow photo render failed");
                    let _ = send_ephemeral_html(
                        bot,
                        state,
                        chat_id,
                        pending.thread_id,
                        pending.reply_to,
                        "Не удалось сделать картинку. Попробуйте еще раз.",
                    )
                    .await;
                    return Ok(());
                }
            };
            let sent = match send_png_photo_with_markup(
                bot,
                &state.metrics,
                chat_id,
                pending.thread_id,
                pending.reply_to,
                rendered.bytes,
                Some(crate::bot::telegram::delete_button_markup(
                    q.from.id.0 as i64,
                    None,
                )),
            )
            .await
            {
                Ok(s) => s,
                Err(err) => {
                    put_back_pending_qs_overflow(token.to_owned(), Arc::clone(&pending));
                    warn!(target: super::LOG_TARGET, error = %err, "qs overflow photo send failed");
                    let _ = send_ephemeral_html(
                        bot,
                        state,
                        chat_id,
                        pending.thread_id,
                        pending.reply_to,
                        "Не удалось сделать картинку. Попробуйте еще раз.",
                    )
                    .await;
                    return Ok(());
                }
            };
            delete_qs_overflow_panel(bot, state, chat_id, panel_msg_id).await;
            crate::bot::telegram::record_bot_message_owner(
                state,
                chat_id,
                sent.id,
                Some(q.from.id.0 as i64),
            );
            let _ = crate::bot::telegram::schedule_content_message_cleanup(
                bot,
                state,
                chat_id,
                sent.id,
                None,
                Some(sent.id),
            )
            .await;
        }
        "one" => {
            let _ = bot
                .answer_callback_query(q.id.clone())
                .text("Сохраняю 1 стикер…")
                .await
                .inspect_err(|err| state.metrics.record_telegram_error(err));
            match save_stickers_to_pack(
                bot,
                state,
                chat_id,
                pending.thread_id,
                pending.reply_to,
                std::slice::from_ref(&pending.squeezed_webp),
                &pending.emoji_list,
                &pending.chat_title,
                pending.source_message_id,
                pending.author_user_id,
                Some(q.from.id.0),
            )
            .await
            {
                Ok(
                    SaveStickersOutcome::Saved
                    | SaveStickersOutcome::Requeued
                    | SaveStickersOutcome::PartialRollback,
                ) => {
                    delete_qs_overflow_panel(bot, state, chat_id, panel_msg_id).await;
                }
                Ok(SaveStickersOutcome::RetryableFailure) => {
                    put_back_pending_qs_overflow(token.to_owned(), Arc::clone(&pending));
                }
                Err(err) => {
                    put_back_pending_qs_overflow(token.to_owned(), Arc::clone(&pending));
                    warn!(target: super::LOG_TARGET, error = %err, "qs overflow save one failed");
                    let _ = send_ephemeral_html(
                        bot,
                        state,
                        chat_id,
                        pending.thread_id,
                        pending.reply_to,
                        "Не удалось сохранить стикер. Попробуйте еще раз.",
                    )
                    .await;
                    return Ok(());
                }
            }
        }
        "sp" => {
            let Some(chunks) = pending.split_webp_chunks.clone() else {
                answer_qs_overflow_alert(
                    bot,
                    state,
                    q,
                    "Не удалось разбить цитату на читаемые стикеры.",
                )
                .await;
                return Ok(());
            };
            let chunks: Vec<Vec<u8>> = chunks.into_iter().take(MAX_SPLIT_STICKERS).collect();
            if chunks.is_empty() {
                answer_qs_overflow_alert(
                    bot,
                    state,
                    q,
                    "Не удалось разбить цитату на читаемые стикеры.",
                )
                .await;
                return Ok(());
            }
            let _ = bot
                .answer_callback_query(q.id.clone())
                .text("Сохраняю серию…")
                .await
                .inspect_err(|err| state.metrics.record_telegram_error(err));
            match save_stickers_to_pack(
                bot,
                state,
                chat_id,
                pending.thread_id,
                pending.reply_to,
                &chunks,
                &pending.emoji_list,
                &pending.chat_title,
                pending.source_message_id,
                pending.author_user_id,
                Some(q.from.id.0),
            )
            .await
            {
                Ok(
                    SaveStickersOutcome::Saved
                    | SaveStickersOutcome::Requeued
                    | SaveStickersOutcome::PartialRollback,
                ) => {
                    delete_qs_overflow_panel(bot, state, chat_id, panel_msg_id).await;
                }
                Ok(SaveStickersOutcome::RetryableFailure) => {
                    put_back_pending_qs_overflow(token.to_owned(), Arc::clone(&pending));
                }
                Err(err) => {
                    put_back_pending_qs_overflow(token.to_owned(), Arc::clone(&pending));
                    warn!(target: super::LOG_TARGET, error = %err, "qs overflow save series failed");
                    let _ = send_ephemeral_html(
                        bot,
                        state,
                        chat_id,
                        pending.thread_id,
                        pending.reply_to,
                        "Не удалось сохранить серию стикеров. Попробуйте еще раз.",
                    )
                    .await;
                    return Ok(());
                }
            }
        }
        _ => {
            answer_qs_overflow_alert(bot, state, q, "Кнопка устарела.").await;
        }
    }

    Ok(())
}

/// Handle `/qd` — delete replied sticker from ANY stickerpack owned by this chat (admin only).
pub async fn handle_quote_delete(bot: &AppBot, state: &AppState, msg: &Message) -> AppResult<()> {
    let chat_id = msg.chat.id;
    let thread_id = msg.thread_id;

    if chat_id.0 > 0 {
        send_ephemeral_html(
            bot,
            state,
            chat_id,
            thread_id,
            Some(msg.id),
            "Команда <code>/qd</code> работает только в группах.",
        )
        .await?;
        return Ok(());
    }

    if !is_message_from_chat_admin_cached(bot, state, msg).await {
        send_ephemeral_html(
            bot,
            state,
            chat_id,
            thread_id,
            Some(msg.id),
            "Удалять стикеры из пака чата могут только администраторы.",
        )
        .await?;
        return Ok(());
    }

    let Some(sticker) = msg.reply_to_message().and_then(|m| m.sticker()) else {
        send_ephemeral_html(
            bot,
            state,
            chat_id,
            thread_id,
            Some(msg.id),
            "Ответьте командой <code>/qd</code> на стикер из стикерпака этого чата.",
        )
        .await?;
        return Ok(());
    };

    let Some(set_name) = sticker.set_name.as_deref() else {
        send_ephemeral_html(
            bot,
            state,
            chat_id,
            thread_id,
            Some(msg.id),
            "Этот стикер не из пака этого чата.",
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
        send_ephemeral_html(
            bot,
            state,
            chat_id,
            thread_id,
            Some(msg.id),
            "Этот стикер не из пака этого чата.",
        )
        .await?;
        return Ok(());
    };

    match bot.delete_sticker_from_set(sticker.file.id.0.clone()).await {
        Ok(_) => {
            state
                .metrics
                .record_sticker_pack_op(StickerPackOp::Delete, StickerPackOutcome::Ok);
        }
        Err(err) => {
            state
                .metrics
                .record_sticker_pack_op(StickerPackOp::Delete, StickerPackOutcome::Error);
            state.metrics.record_telegram_error(&err);
            let err_str = err.to_string();
            if is_sticker_not_found(&err_str) {
                let exact_cnt = bot
                    .get_sticker_set(&pack.pack_name)
                    .await
                    .inspect_err(|err| state.metrics.record_telegram_error(err))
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
                send_ephemeral_html(
                    bot,
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    "Этот стикер уже удален из стикерпака чата.",
                )
                .await?;
                return Ok(());
            }
            warn!(
                target: super::LOG_TARGET,
                error = %err_str,
                chat_id = chat_id.0,
                pack_name = %pack.pack_name,
                "deleteStickerFromSet failed"
            );
            drop(_pack_guard);
            send_ephemeral_html(
                bot,
                state,
                chat_id,
                thread_id,
                Some(msg.id),
                "Не удалось удалить стикер из пака. Попробуйте еще раз позже.",
            )
            .await?;
            return Ok(());
        }
    }

    let reply_text = match bot
        .get_sticker_set(&pack.pack_name)
        .await
        .inspect_err(|err| state.metrics.record_telegram_error(err))
    {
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
                "Удален последний стикер из «{}», поэтому Telegram удалил пустой пак. Следующий <code>/qs</code> создаст новый. 🗑",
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
    send_ephemeral_html(bot, state, chat_id, thread_id, Some(msg.id), &reply_text).await?;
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
        send_ephemeral_html(
            bot,
            state,
            chat_id,
            thread_id,
            Some(msg.id),
            "Команда <code>/qpos</code> работает только в группах.",
        )
        .await?;
        return Ok(());
    }

    if !is_message_from_chat_admin_cached(bot, state, msg).await {
        send_ephemeral_html(
            bot,
            state,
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
            send_ephemeral_html(
                bot,
                state,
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
        send_ephemeral_html(
            bot,
            state,
            chat_id,
            thread_id,
            Some(msg.id),
            "Ответьте командой <code>/qpos &lt;номер&gt;</code> на стикер из стикерпака этого чата.",
        )
        .await?;
        return Ok(());
    };

    let Some(set_name) = sticker.set_name.as_deref() else {
        send_ephemeral_html(
            bot,
            state,
            chat_id,
            thread_id,
            Some(msg.id),
            "Этот стикер не из пака этого чата.",
        )
        .await?;
        return Ok(());
    };

    let Some(pack) = quotes::get_pack_by_name(state.db.pool(), chat_id.0, set_name).await? else {
        send_ephemeral_html(
            bot,
            state,
            chat_id,
            thread_id,
            Some(msg.id),
            "Этот стикер не из пака этого чата.",
        )
        .await?;
        return Ok(());
    };

    match bot
        .set_sticker_position_in_set(sticker.file.id.0.clone(), pos - 1)
        .await
    {
        Ok(_) => {
            state
                .metrics
                .record_sticker_pack_op(StickerPackOp::Reorder, StickerPackOutcome::Ok);
            send_ephemeral_html(
                bot,
                state,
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
            state
                .metrics
                .record_sticker_pack_op(StickerPackOp::Reorder, StickerPackOutcome::Error);
            state.metrics.record_telegram_error(&err);
            warn!(
                target: super::LOG_TARGET,
                error = %err,
                chat_id = chat_id.0,
                pack_name = %pack.pack_name,
                "setStickerPositionInSet failed"
            );
            send_ephemeral_html(
                bot,
                state,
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
