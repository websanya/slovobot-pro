use std::sync::atomic::Ordering;
use std::time::Duration;

use chrono::Utc;
use rand::RngExt;
use teloxide::payloads::{SendAnimationSetters, SendAudioSetters, SendStickerSetters};
use teloxide::prelude::*;
use teloxide::types::{InputFile, ReplyParameters};
use tracing::{debug, warn};

use crate::bot::AppState;
use crate::bot::commands::{
    BotCommand, dm_commands_text, group_commands_text, parse_batch_count, parse_command,
};
use crate::bot::quote_handler::{
    enqueue_dm_forwarded_quote, extract_forward_json, handle_qsettings_callback,
    handle_qsettings_command, handle_quote_command, handle_quote_delete, handle_quote_save,
};
use crate::bot::telegram::{
    chat_type_str, extract_media_info, extract_profanity_skip_ranges, extract_quote_entities,
    is_forum_chat, is_group_chat, is_message_from_chat_admin, is_thread_not_found, send_html,
};
use crate::db::archive::{self, NewMessage};
use crate::db::media_pool;
use crate::db::nofuck::{self, ChallengeStartOutcome};
use crate::db::rep;
use crate::db::stats::{self as db_stats, CounterIncrement};
use crate::db::toxic;
use crate::error::AppResult;
use crate::features::jokes::{self, AiJokeOutcome};
use crate::features::profanity::contains_profanity;
use crate::features::reputation::{
    RatingCommandsAction, format_leaderboard, format_rep_outcome, format_triggers_message,
    match_rep_trigger, parse_rating_commands_args,
};
use crate::features::stats::{
    compute_hot_threads_24h, format_chat_stat, format_hot_threads, format_top_words,
    format_user_chat_me, format_user_dm_me,
};
use crate::features::text::{count_emojis, escape_html, format_ru_duration, tokenize_words};
use crate::features::toxic::{
    format_nomination_outcome, format_passive_outcome, is_toxic_reply_trigger,
};

pub async fn handle_message(bot: Bot, msg: Message, state: AppState) -> ResponseResult<()> {
    state.metrics.updates_total.fetch_add(1, Ordering::Relaxed);
    if let Err(err) = process_message(&bot, &msg, &state).await {
        warn!(
            error = %err,
            chat_id = msg.chat.id.0,
            msg_id = msg.id.0,
            "error handling incoming message"
        );
    }
    Ok(())
}

pub async fn handle_callback_query(
    bot: Bot,
    q: CallbackQuery,
    state: AppState,
) -> ResponseResult<()> {
    state.metrics.updates_total.fetch_add(1, Ordering::Relaxed);
    if let Err(err) = handle_qsettings_callback(&bot, &state, &q).await {
        warn!(error = %err, "error handling callback query");
    }
    Ok(())
}

async fn process_message(bot: &Bot, msg: &Message, state: &AppState) -> AppResult<()> {
    let chat_id = msg.chat.id;
    let thread_id = msg.thread_id;
    let is_group = is_group_chat(&msg.chat);
    let text_opt = msg.text().or_else(|| msg.caption());

    // 1. Always ingest message metadata & analytics into PostgreSQL 17
    ingest_message(msg, state).await?;

    // 2. Check /nofuck_challenge profanity in groups (STRICTLY in-group alert, ZERO DMs!)
    if is_group
        && let (Some(user), Some(text)) = (msg.from.as_ref(), text_opt)
        && !user.is_bot
        && !text.trim_start().starts_with('/')
    {
        let entities = extract_quote_entities(msg);
        let skip = extract_profanity_skip_ranges(text, &entities);
        if contains_profanity(text, &skip)
            && let Some(violation) =
                nofuck::record_violation(state.db.pool(), chat_id.0, user.id.0 as i64, Utc::now())
                    .await?
        {
            state
                .metrics
                .nofuck_violations_total
                .fetch_add(1, Ordering::Relaxed);
            let label = format_user_label(user);
            let dur = format_ru_duration(violation.streak_secs);
            let record_note = if violation.is_new_record && violation.streak_secs >= 60 {
                "\nНовый личный рекорд! 🏆"
            } else {
                ""
            };
            let alert = format!(
                "{} нарушил условия вызова «Без матов» ⚡️\n\
                 Результат: {} без нецензурной лексики.{record_note}\n\n\
                 Рейтинги /nofuck_challenge обновлены ✨",
                escape_html(&label),
                dur,
            );
            let _ = send_html(bot, chat_id, thread_id, Some(msg.id), &alert).await;
        }
    }

    // 3. DM forwarded messages -> debounced multi-bubble quote sticker!
    if !is_group && msg.forward_origin().is_some() {
        return enqueue_dm_forwarded_quote(bot.clone(), state.clone(), msg).await;
    }

    // 4. Unified command dispatch (ASCII + Cyrillic /анек /иа + Emoji /🔥)
    if let Some(text) = text_opt
        && let Some(cmd) = parse_command(text, &state.bot_username)
    {
        state.metrics.commands_total.fetch_add(1, Ordering::Relaxed);
        return dispatch_command(bot, state, msg, cmd.kind, &cmd.args).await;
    }

    // 5. Group non-command reply triggers: media rating (+/-), toxic nomination, reputation, passive toxic RNG
    if is_group
        && let (Some(actor), Some(replied)) = (msg.from.as_ref(), msg.reply_to_message())
        && !actor.is_bot
    {
        // Ignore Telegram Forum's implicit topic-root pointer
        if msg.is_topic_message && Some(replied.id.0) == msg.thread_id.map(|t| t.0.0) {
            return Ok(());
        }

        if let Some(text) = text_opt {
            // 5a. Rating a bot-sent GIF or sticker with "+" / "-"
            if replied.from.as_ref().map(|u| u.id.0 as i64) == Some(state.bot_user_id) {
                let t = text.trim();
                let vote = match t {
                    "+" | "👍" => Some(1i16),
                    "-" | "👎" => Some(-1i16),
                    _ => None,
                };
                if let Some(v) = vote
                    && let Some(outcome) = media_pool::vote_on_sent_media(
                        state.db.pool(),
                        chat_id.0,
                        replied.id.0,
                        actor.id.0 as i64,
                        v,
                    )
                    .await?
                {
                    let kind_ru = if outcome.pool_kind == "gif" {
                        "Гифка"
                    } else {
                        "Стикер"
                    };
                    let status_ru = match outcome.new_status.as_str() {
                        "approved" => "одобрена ✅",
                        "banned" => "скрыта из пула 🚫",
                        _ => "оценена",
                    };
                    let _ = send_html(
                        bot,
                        chat_id,
                        thread_id,
                        Some(msg.id),
                        &format!("{kind_ru} {status_ru} (рейтинг: {})", outcome.score),
                    )
                    .await;
                    return Ok(());
                }
            }

            // 5b. Toxic plain-text trigger: reply "Токсик" / "Токсик."
            if is_toxic_reply_trigger(text) {
                if let Some(target) = replied.from.as_ref() {
                    if target.is_bot {
                        return Ok(());
                    }
                    return handle_toxic_nomination(bot, state, msg, actor, target).await;
                }
                return Ok(());
            }

            // 5c. Reputation reply triggers (+ / -, -10..10, custom words & emojis)
            if let Some(target) = replied.from.as_ref()
                && !target.is_bot
                && target.id != actor.id
            {
                let triggers = rep::get_chat_triggers(state.db.pool(), chat_id.0).await?;
                if let Some((delta, matched_trigger)) =
                    match_rep_trigger(text, &triggers, state.cfg.reputation.max_delta)
                {
                    let outcome = rep::apply_reputation_change(
                        state.db.pool(),
                        chat_id.0,
                        actor.id.0 as i64,
                        target.id.0 as i64,
                        msg.id.0,
                        delta,
                        &matched_trigger,
                        &state.cfg.reputation,
                        Utc::now(),
                    )
                    .await?;
                    state
                        .metrics
                        .rep_changes_total
                        .fetch_add(1, Ordering::Relaxed);

                    let notify_chat = rep::is_rating_enabled(state.db.pool(), chat_id.0).await?;
                    if notify_chat {
                        let muted =
                            rep::is_rating_muted(state.db.pool(), chat_id.0, target.id.0 as i64)
                                .await?;
                        let giver_label = user_display_name(actor);
                        let target_label = if muted {
                            user_display_name(target)
                        } else {
                            format_user_label(target)
                        };
                        if let Some(reply_text) =
                            format_rep_outcome(&giver_label, &target_label, &outcome)
                        {
                            let _ =
                                send_html(bot, chat_id, thread_id, Some(msg.id), &reply_text).await;
                        }
                    }
                    return Ok(());
                }
            }
        }

        // 5d. Passive hidden toxic mechanics (1% crown knockoff / 10% contagion) when replying to current toxic
        if let Some(target) = replied.from.as_ref()
            && !target.is_bot
        {
            let (roll_knockoff, roll_contagion) = {
                let mut rng = rand::rng();
                (
                    rng.random_range(0u16..10_000),
                    rng.random_range(0u16..10_000),
                )
            };
            let passive = toxic::try_passive_toxic_interaction(
                state.db.pool(),
                chat_id.0,
                actor.id.0 as i64,
                target.id.0 as i64,
                roll_knockoff,
                roll_contagion,
                &state.cfg.toxic,
                Utc::now(),
            )
            .await?;

            if let Some(text) = format_passive_outcome(
                &user_mention(actor),
                &user_mention(target),
                &passive,
                &state.cfg.toxic,
            ) {
                state
                    .metrics
                    .toxic_events_total
                    .fetch_add(1, Ordering::Relaxed);
                let _ = send_html(bot, chat_id, thread_id, Some(msg.id), &text).await;
            }
        }
    }

    Ok(())
}

async fn ingest_message(msg: &Message, state: &AppState) -> AppResult<()> {
    let pool = state.db.pool();
    let chat_id = msg.chat.id.0;

    archive::upsert_chat(
        pool,
        chat_id,
        chat_type_str(&msg.chat),
        msg.chat.title(),
        msg.chat.username(),
        is_forum_chat(&msg.chat),
    )
    .await?;

    let mut sender_name_cache = None;
    if let Some(user) = msg.from.as_ref() {
        archive::upsert_user(
            pool,
            user.id.0 as i64,
            user.username.as_deref(),
            &user.first_name,
            user.last_name.as_deref(),
            user.is_bot,
        )
        .await?;
        archive::touch_chat_member(pool, chat_id, user.id.0 as i64).await?;
        sender_name_cache = Some(user_display_name(user));
    } else if let Some(sc) = msg.sender_chat.as_ref() {
        sender_name_cache = sc.title().map(str::to_owned);
    }

    let (media_type, file_id, file_unique_id) = extract_media_info(msg);
    let text = msg.text().or_else(|| msg.caption());
    let entities = extract_quote_entities(msg);
    let entities_json = if entities.is_empty() {
        None
    } else {
        serde_json::to_value(&entities).ok()
    };
    let forward_origin = extract_forward_json(msg);

    let new_msg = NewMessage {
        chat_id,
        message_id: msg.id.0,
        message_thread_id: msg.thread_id.map(|t| t.0.0),
        user_id: msg.from.as_ref().map(|u| u.id.0 as i64),
        sender_chat_id: msg.sender_chat.as_ref().map(|c| c.id.0),
        sender_name_cache: sender_name_cache.as_deref(),
        reply_to_message_id: msg.reply_to_message().map(|r| r.id.0),
        forward_origin,
        text,
        entities: entities_json,
        media_type,
        file_id: file_id.as_deref(),
        file_unique_id: file_unique_id.as_deref(),
        is_topic_message: msg.is_topic_message,
        created_at: msg.date,
    };
    archive::insert_message(pool, &new_msg).await?;
    state
        .metrics
        .messages_archived_total
        .fetch_add(1, Ordering::Relaxed);

    // Analytics & media pool indexing for non-bot users
    if let Some(user) = msg.from.as_ref()
        && !user.is_bot
    {
        let (tokens, word_count, char_count, emoji_count, is_command) = match text {
            Some(t) => {
                let is_cmd = t.trim_start().starts_with('/');
                let (toks, wc) = if is_cmd {
                    (std::collections::BTreeMap::new(), 0)
                } else {
                    tokenize_words(t, state.cfg.analytics.min_word_len)
                };
                (toks, wc, t.chars().count() as i64, count_emojis(t), is_cmd)
            }
            None => (std::collections::BTreeMap::new(), 0, 0, 0, false),
        };

        let inc = CounterIncrement {
            word_count,
            char_count,
            emoji_count,
            is_command,
            media_type: media_type.to_owned(),
            is_reply: msg.reply_to_message().is_some(),
            is_forward: msg.forward_origin().is_some(),
        };
        db_stats::record_message_analytics(
            pool,
            chat_id,
            user.id.0 as i64,
            &inc,
            &tokens,
            msg.date,
        )
        .await?;

        // Index GIFs & stickers from groups into the shared media pool
        if is_group_chat(&msg.chat) {
            if let Some(anim) = msg.animation() {
                let _ = media_pool::index_media(
                    pool,
                    "gif",
                    &anim.file.unique_id.0,
                    &anim.file.id.0,
                    chat_id,
                    Some(user.id.0 as i64),
                )
                .await;
            } else if let Some(st) = msg.sticker() {
                let _ = media_pool::index_media(
                    pool,
                    "sticker",
                    &st.file.unique_id.0,
                    &st.file.id.0,
                    chat_id,
                    Some(user.id.0 as i64),
                )
                .await;
            }
        }
    }

    Ok(())
}

async fn dispatch_command(
    bot: &Bot,
    state: &AppState,
    msg: &Message,
    cmd: BotCommand,
    args: &str,
) -> AppResult<()> {
    let chat_id = msg.chat.id;
    let thread_id = msg.thread_id;
    let is_group = is_group_chat(&msg.chat);
    let rule_enabled = state.cfg.storage.rule_audio_dir.is_some();

    match cmd {
        BotCommand::Start => {
            if is_group {
                send_html(
                    bot,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    "Готов к работе! Статистика, репутация, токсик, цитаты <code>/q</code> и анекдоты уже активны.\nСписок команд — /commands",
                )
                .await?;
            } else if args.eq_ignore_ascii_case("me") {
                return handle_me_command(bot, state, msg).await;
            } else {
                send_html(
                    bot,
                    chat_id,
                    None,
                    Some(msg.id),
                    &dm_commands_text(rule_enabled),
                )
                .await?;
            }
        }
        BotCommand::Help | BotCommand::Commands => {
            let text = if is_group {
                group_commands_text(rule_enabled)
            } else {
                dm_commands_text(rule_enabled)
            };
            send_html(bot, chat_id, thread_id, Some(msg.id), &text).await?;
        }
        BotCommand::Stat => {
            if !is_group {
                send_html(
                    bot,
                    chat_id,
                    None,
                    Some(msg.id),
                    "Команда /stat работает в групповых чатах. В ЛС используйте /me и /top.",
                )
                .await?;
                return Ok(());
            }
            let summary = db_stats::get_chat_stats(state.db.pool(), chat_id.0).await?;
            send_html(
                bot,
                chat_id,
                thread_id,
                Some(msg.id),
                &format_chat_stat(&summary),
            )
            .await?;
        }
        BotCommand::Me => {
            handle_me_command(bot, state, msg).await?;
        }
        BotCommand::Top => {
            if is_group {
                let words = db_stats::get_chat_top_words(state.db.pool(), chat_id.0, 100).await?;
                let title = format!("Топ-100 слов чата {}", msg.chat.title().unwrap_or(""));
                send_html(
                    bot,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    &format_top_words(&title, &words),
                )
                .await?;
            } else if let Some(user) = msg.from.as_ref() {
                let words =
                    db_stats::get_user_top_words(state.db.pool(), user.id.0 as i64, 100).await?;
                send_html(
                    bot,
                    chat_id,
                    None,
                    Some(msg.id),
                    &format_top_words("Топ-100 ваших самых частых слов", &words),
                )
                .await?;
            }
        }
        BotCommand::HotThreads => {
            if !is_group {
                send_html(
                    bot,
                    chat_id,
                    None,
                    Some(msg.id),
                    "Команда /🔥 работает в групповых чатах.",
                )
                .await?;
                return Ok(());
            }
            let now = Utc::now();
            let threads = compute_hot_threads_24h(state.db.pool(), chat_id.0, now, 10).await?;
            let html = format_hot_threads(chat_id.0, &threads, now);
            send_html(bot, chat_id, thread_id, Some(msg.id), &html).await?;
        }
        BotCommand::Toxic => {
            if !is_group {
                send_html(
                    bot,
                    chat_id,
                    None,
                    Some(msg.id),
                    "Команда /toxic работает в групповых чатах.",
                )
                .await?;
                return Ok(());
            }
            // If used as a reply, treat `/toxic` reply as nomination just like "Токсик."
            if let (Some(actor), Some(replied)) = (msg.from.as_ref(), msg.reply_to_message())
                && !(msg.is_topic_message && Some(replied.id.0) == msg.thread_id.map(|t| t.0.0))
                && let Some(target) = replied.from.as_ref()
                && !target.is_bot
            {
                return handle_toxic_nomination(bot, state, msg, actor, target).await;
            }
            let curr = toxic::get_toxic_state(state.db.pool(), chat_id.0).await?;
            let reply = match curr.and_then(|s| s.current_user_id) {
                Some(uid) => {
                    let mention = match archive::get_user(state.db.pool(), uid).await? {
                        Some(u) => u.mention_label(),
                        None => format!("id:{uid}"),
                    };
                    format!("Токсик чата: {} 🙊", escape_html(&mention))
                }
                None => {
                    "Сейчас в чате нет токсика 😇\nОтветьте на сообщение словом «Токсик», чтобы назначить первого."
                        .to_owned()
                }
            };
            send_html(bot, chat_id, thread_id, Some(msg.id), &reply).await?;
        }
        BotCommand::NofuckChallenge => {
            if !is_group {
                send_html(
                    bot,
                    chat_id,
                    None,
                    Some(msg.id),
                    "Вызов «Без мата» работает в групповых чатах (уведомления приходят только в чат, без спама в ЛС).",
                )
                .await?;
                return Ok(());
            }
            let Some(user) = msg.from.as_ref() else {
                return Ok(());
            };
            let now = Utc::now();
            let outcome =
                nofuck::start_or_status(state.db.pool(), chat_id.0, user.id.0 as i64, now).await?;
            let board = nofuck::get_leaderboard(state.db.pool(), chat_id.0, 15).await?;

            let mut text = match outcome {
                ChallengeStartOutcome::Started { best_secs, .. } => {
                    if best_secs > 0 {
                        format!(
                            "Вы начали новую серию в вызове «Без мата» 👮‍♂️\n\
                             Ваш лучший результат: {}.\n\
                             Удачи 😉",
                            format_ru_duration(best_secs)
                        )
                    } else {
                        "Вы начали новую серию в вызове «Без мата» 👮‍♂️\nУдачи 😉".to_owned()
                    }
                }
                ChallengeStartOutcome::AlreadyActive {
                    current_secs,
                    best_secs,
                } => {
                    format!(
                        "Ваш вызов «Без мата» активен 👮‍♂️\n\
                         Текущая серия: {}\n\
                         Лучший результат: {}",
                        format_ru_duration(current_secs),
                        format_ru_duration(best_secs)
                    )
                }
            };

            if !board.is_empty() {
                text.push_str("\n\n<b>Без мата 👮‍♂️</b>\n");
                for (i, entry) in board.iter().enumerate() {
                    let dur = format_ru_duration(entry.effective_best_secs(now));
                    let marker = if entry.active { "🟢" } else { "⚪" };
                    text.push_str(&format!(
                        "{}. {marker} {} : {} ({})\n",
                        i + 1,
                        escape_html(&entry.display_name()),
                        dur,
                        entry.attempts
                    ));
                }
            }
            send_html(bot, chat_id, thread_id, Some(msg.id), &text).await?;
        }
        BotCommand::Rating => {
            if !is_group {
                send_html(
                    bot,
                    chat_id,
                    None,
                    Some(msg.id),
                    "Команда /rating работает в группах.",
                )
                .await?;
                return Ok(());
            }
            let entries = rep::get_rating_leaderboard(state.db.pool(), chat_id.0, 25).await?;
            let title = msg.chat.title().unwrap_or("чата");
            send_html(
                bot,
                chat_id,
                thread_id,
                Some(msg.id),
                &format_leaderboard(title, &entries),
            )
            .await?;
        }
        BotCommand::RatingSwitch => {
            if !is_group {
                return Ok(());
            }
            if !is_message_from_chat_admin(bot, msg).await {
                send_html(
                    bot,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    "Переключать уведомления о репутации могут только администраторы чата.",
                )
                .await?;
                return Ok(());
            }
            let enabled = rep::toggle_rating_switch(state.db.pool(), chat_id.0).await?;
            let reply = if enabled {
                "Уведомления об изменении репутации включены 🔔"
            } else {
                "Уведомления об изменении репутации выключены 🔕 (баллы продолжают начисляться)."
            };
            send_html(bot, chat_id, thread_id, Some(msg.id), reply).await?;
        }
        BotCommand::RatingMute => {
            if !is_group {
                return Ok(());
            }
            let Some(u) = msg.from.as_ref() else {
                return Ok(());
            };
            let muted = rep::toggle_rating_mute(state.db.pool(), chat_id.0, u.id.0 as i64).await?;
            let reply = if muted {
                "Теперь бот не будет упоминать вас через @ при изменении репутации."
            } else {
                "Упоминания при изменении репутации снова включены."
            };
            send_html(bot, chat_id, thread_id, Some(msg.id), reply).await?;
        }
        BotCommand::RatingCommands => {
            if !is_group {
                return Ok(());
            }
            let action = parse_rating_commands_args(args);
            match action {
                RatingCommandsAction::Show => {
                    let triggers = rep::get_chat_triggers(state.db.pool(), chat_id.0).await?;
                    send_html(
                        bot,
                        chat_id,
                        thread_id,
                        Some(msg.id),
                        &escape_html(&format_triggers_message(&triggers, false)),
                    )
                    .await?;
                }
                RatingCommandsAction::InvalidUsage => {
                    let triggers = rep::get_chat_triggers(state.db.pool(), chat_id.0).await?;
                    send_html(
                        bot,
                        chat_id,
                        thread_id,
                        Some(msg.id),
                        &format!(
                            "Неверный формат команды.\n\n{}",
                            escape_html(&format_triggers_message(&triggers, false))
                        ),
                    )
                    .await?;
                }
                RatingCommandsAction::Edit {
                    is_emoji,
                    delta,
                    op,
                    items,
                } => {
                    if !is_message_from_chat_admin(bot, msg).await {
                        send_html(
                            bot,
                            chat_id,
                            thread_id,
                            Some(msg.id),
                            "Менять команды и эмодзи рейтинга могут только администраторы чата.",
                        )
                        .await?;
                        return Ok(());
                    }
                    let updated = rep::edit_chat_triggers(
                        state.db.pool(),
                        chat_id.0,
                        is_emoji,
                        delta,
                        op,
                        &items,
                    )
                    .await?;
                    send_html(
                        bot,
                        chat_id,
                        thread_id,
                        Some(msg.id),
                        &escape_html(&format_triggers_message(&updated, true)),
                    )
                    .await?;
                }
                RatingCommandsAction::Reset { delta } => {
                    if !is_message_from_chat_admin(bot, msg).await {
                        send_html(
                            bot,
                            chat_id,
                            thread_id,
                            Some(msg.id),
                            "Менять команды и эмодзи рейтинга могут только администраторы чата.",
                        )
                        .await?;
                        return Ok(());
                    }
                    let updated =
                        rep::reset_chat_triggers(state.db.pool(), chat_id.0, delta).await?;
                    send_html(
                        bot,
                        chat_id,
                        thread_id,
                        Some(msg.id),
                        &escape_html(&format_triggers_message(&updated, true)),
                    )
                    .await?;
                }
            }
        }
        BotCommand::Anek => match jokes::get_random_anekdot(state.db.pool(), &state.http).await? {
            Some(joke) => {
                send_html(
                    bot,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    &jokes::format_anekdot_html(&joke),
                )
                .await?;
            }
            None => {
                send_html(
                    bot,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    "Не удалось загрузить анекдот с anekdot.ru — попробуйте чуть позже.",
                )
                .await?;
            }
        },
        BotCommand::AiAnek => {
            let uid = msg
                .from
                .as_ref()
                .map(|u| u.id.0 as i64)
                .unwrap_or(chat_id.0);
            state
                .metrics
                .llm_requests_total
                .fetch_add(1, Ordering::Relaxed);
            match jokes::generate_ai_joke(
                &state.llm_http,
                &state.cfg.llm,
                &state.llm_cooldowns,
                uid,
                Some(args),
            )
            .await
            {
                AiJokeOutcome::Joke(j) => {
                    send_html(bot, chat_id, thread_id, Some(msg.id), &escape_html(&j)).await?;
                }
                AiJokeOutcome::NotConfigured => {
                    send_html(
                        bot,
                        chat_id,
                        thread_id,
                        Some(msg.id),
                        "ИИ-анекдоты пока не настроены (не задан LLM_API_KEY).",
                    )
                    .await?;
                }
                AiJokeOutcome::Cooldown(secs) => {
                    send_html(
                        bot,
                        chat_id,
                        thread_id,
                        Some(msg.id),
                        &format!("Подождите {secs} сек. перед следующим ИИ-анекдотом ⏳"),
                    )
                    .await?;
                }
                AiJokeOutcome::UpstreamError(err) => {
                    state
                        .metrics
                        .llm_errors_total
                        .fetch_add(1, Ordering::Relaxed);
                    warn!(error = %err, "LLM joke request failed");
                    send_html(
                        bot,
                        chat_id,
                        thread_id,
                        Some(msg.id),
                        "Нейросеть временно не ответила, попробуйте еще раз позже.",
                    )
                    .await?;
                }
            }
        }
        BotCommand::Gif | BotCommand::Gfi => {
            if !is_group {
                return Ok(());
            }
            if !media_pool::is_gif_enabled(state.db.pool(), chat_id.0).await? {
                send_html(
                    bot,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    "Гифки отключены в этом чате.",
                )
                .await?;
                return Ok(());
            }
            let approved_only = matches!(cmd, BotCommand::Gif);
            let count = parse_batch_count(args);
            let pool_scope = (!state.cfg.storage.is_global_media_pool()).then_some(chat_id.0);
            let items =
                media_pool::fetch_gifs(state.db.pool(), pool_scope, approved_only, count).await?;
            if items.is_empty() {
                let empty_msg = if approved_only {
                    "Одобренных гифок пока нет. Используйте /gfi и оцените понравившиеся ответом «+»."
                } else {
                    "Непросмотренных гифок пока нет — отправьте пару GIF в чат, и пул начнет наполняться!"
                };
                send_html(bot, chat_id, thread_id, Some(msg.id), empty_msg).await?;
                return Ok(());
            }
            // Send sequentially (Telegram Bot API forbids animations in sendMediaGroup) with gentle pacing
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    tokio::time::sleep(Duration::from_millis(220)).await;
                }
                let mut req = bot.send_animation(
                    chat_id,
                    InputFile::file_id(teloxide::types::FileId(item.file_id.clone())),
                );
                if let Some(tid) = thread_id {
                    req = req.message_thread_id(tid);
                }
                if idx == 0 {
                    req = req.reply_parameters(
                        ReplyParameters::new(msg.id).allow_sending_without_reply(),
                    );
                }
                let sent = match req.await {
                    Ok(m) => Some(m),
                    Err(err) if thread_id.is_some() && is_thread_not_found(&err) => bot
                        .send_animation(
                            chat_id,
                            InputFile::file_id(teloxide::types::FileId(item.file_id.clone())),
                        )
                        .await
                        .ok(),
                    Err(err) => {
                        debug!(error = %err, media_id = item.id, "failed to send gif from pool");
                        None
                    }
                };
                if let Some(m) = sent {
                    let _ = media_pool::record_bot_sent_media(
                        state.db.pool(),
                        chat_id.0,
                        m.id.0,
                        item.id,
                    )
                    .await;
                }
            }
        }
        BotCommand::GifOff => {
            if !is_group {
                return Ok(());
            }
            if !is_message_from_chat_admin(bot, msg).await {
                send_html(
                    bot,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    "Управлять гифками могут только администраторы чата.",
                )
                .await?;
                return Ok(());
            }
            let enabled = media_pool::toggle_gif_enabled(state.db.pool(), chat_id.0).await?;
            let reply = if enabled {
                "Гифки в этом чате снова включены 🎬"
            } else {
                "Гифки в этом чате отключены 🚫"
            };
            send_html(bot, chat_id, thread_id, Some(msg.id), reply).await?;
        }
        BotCommand::Sfi | BotCommand::Sif => {
            if !is_group {
                return Ok(());
            }
            let frequent = matches!(cmd, BotCommand::Sif);
            let count = parse_batch_count(args);
            let pool_scope = (!state.cfg.storage.is_global_media_pool()).then_some(chat_id.0);
            let items =
                media_pool::fetch_stickers(state.db.pool(), pool_scope, frequent, count).await?;
            if items.is_empty() {
                send_html(
                    bot,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    "Подходящих стикеров в пуле пока нет — отправляйте стикеры в чат!",
                )
                .await?;
                return Ok(());
            }
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    tokio::time::sleep(Duration::from_millis(220)).await;
                }
                let mut req = bot.send_sticker(
                    chat_id,
                    InputFile::file_id(teloxide::types::FileId(item.file_id.clone())),
                );
                if let Some(tid) = thread_id {
                    req = req.message_thread_id(tid);
                }
                let sent = match req.await {
                    Ok(m) => Some(m),
                    Err(err) if thread_id.is_some() && is_thread_not_found(&err) => bot
                        .send_sticker(
                            chat_id,
                            InputFile::file_id(teloxide::types::FileId(item.file_id.clone())),
                        )
                        .await
                        .ok(),
                    Err(err) => {
                        debug!(error = %err, media_id = item.id, "failed to send sticker from pool");
                        None
                    }
                };
                if let Some(m) = sent {
                    let _ = media_pool::record_bot_sent_media(
                        state.db.pool(),
                        chat_id.0,
                        m.id.0,
                        item.id,
                    )
                    .await;
                }
            }
        }
        BotCommand::Rule => {
            let Some(dir) = state.cfg.storage.rule_audio_dir.as_ref() else {
                send_html(
                    bot,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    "Команда /rule отключена (не задан каталог аудио RULE_AUDIO_DIR).",
                )
                .await?;
                return Ok(());
            };
            let Some(user) = msg.from.as_ref() else {
                return Ok(());
            };
            let mut files = Vec::new();
            if let Ok(mut rd) = tokio::fs::read_dir(dir).await {
                while let Ok(Some(entry)) = rd.next_entry().await {
                    // Reject symlinks and subdirectories so RULE_AUDIO_DIR cannot escape its root
                    let Ok(ft) = entry.file_type().await else {
                        continue;
                    };
                    if !ft.is_file() {
                        continue;
                    }
                    if let Some(name) = entry.file_name().to_str() {
                        let lower = name.to_lowercase();
                        if lower.ends_with(".mp3")
                            || lower.ends_with(".ogg")
                            || lower.ends_with(".m4a")
                        {
                            files.push(name.to_owned());
                        }
                    }
                }
            }
            files.sort();
            match media_pool::find_next_unseen_rule_episode(
                state.db.pool(),
                user.id.0 as i64,
                &files,
            )
            .await?
            {
                Some(filename) => {
                    let full_path = dir.join(&filename);
                    let mut req = bot.send_audio(chat_id, InputFile::file(full_path.clone()));
                    if let Some(tid) = thread_id {
                        req = req.message_thread_id(tid);
                    }
                    match req.await {
                        Ok(_) => {}
                        Err(err) if thread_id.is_some() && is_thread_not_found(&err) => {
                            bot.send_audio(chat_id, InputFile::file(full_path)).await?;
                        }
                        Err(err) => return Err(err.into()),
                    }
                    media_pool::mark_rule_episode_sent(
                        state.db.pool(),
                        user.id.0 as i64,
                        &filename,
                    )
                    .await?;
                }
                None => {
                    send_html(
                        bot,
                        chat_id,
                        thread_id,
                        Some(msg.id),
                        "Вы уже прослушали все доступные выпуски «Говорим по-русски» (или каталог пуст).",
                    )
                    .await?;
                }
            }
        }
        BotCommand::Quote => {
            handle_quote_command(bot, state, msg, args).await?;
        }
        BotCommand::QuoteSave => {
            handle_quote_save(bot, state, msg, args).await?;
        }
        BotCommand::QuoteDelete => {
            handle_quote_delete(bot, state, msg).await?;
        }
        BotCommand::QuoteSettings => {
            handle_qsettings_command(bot, state, msg).await?;
        }
    }

    Ok(())
}

async fn handle_me_command(bot: &Bot, state: &AppState, msg: &Message) -> AppResult<()> {
    let chat_id = msg.chat.id;
    let thread_id = msg.thread_id;
    let Some(user) = msg.from.as_ref() else {
        return Ok(());
    };
    if is_group_chat(&msg.chat) {
        match db_stats::get_user_chat_stats(state.db.pool(), chat_id.0, user.id.0 as i64).await? {
            Some(stat) => {
                let html =
                    format_user_chat_me(&user_display_name(user), &stat, &state.bot_username);
                send_html(bot, chat_id, thread_id, Some(msg.id), &html).await?;
            }
            None => {
                send_html(
                    bot,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    "Информации о вашей активности в этом чате пока недостаточно. Напишите пару сообщений и попробуйте позже 🕓",
                )
                .await?;
            }
        }
    } else {
        let stat = db_stats::get_user_global_stats(state.db.pool(), user.id.0 as i64).await?;
        let html = format_user_dm_me(&user_mention(user), &stat);
        send_html(bot, chat_id, None, Some(msg.id), &html).await?;
    }
    Ok(())
}

async fn handle_toxic_nomination(
    bot: &Bot,
    state: &AppState,
    msg: &Message,
    actor: &teloxide::types::User,
    target: &teloxide::types::User,
) -> AppResult<()> {
    let roll_backfire = {
        let mut rng = rand::rng();
        rng.random_range(0u16..10_000)
    };
    let outcome = toxic::apply_toxic_nomination(
        state.db.pool(),
        msg.chat.id.0,
        actor.id.0 as i64,
        target.id.0 as i64,
        roll_backfire,
        &state.cfg.toxic,
        Utc::now(),
    )
    .await?;
    state
        .metrics
        .toxic_events_total
        .fetch_add(1, Ordering::Relaxed);

    let prev_mention = match &outcome {
        toxic::ToxicNominationOutcome::Stolen { prev_toxic_id, .. } => {
            archive::get_user(state.db.pool(), *prev_toxic_id)
                .await?
                .map(|u| u.mention_label())
        }
        _ => None,
    };

    let reply = format_nomination_outcome(
        &user_mention(actor),
        &user_mention(target),
        prev_mention.as_deref(),
        &outcome,
    );
    send_html(bot, msg.chat.id, msg.thread_id, Some(msg.id), &reply).await?;
    Ok(())
}

fn user_display_name(u: &teloxide::types::User) -> String {
    match &u.last_name {
        Some(l) if !l.trim().is_empty() => format!("{} {}", u.first_name, l),
        _ => u.first_name.clone(),
    }
}

fn user_mention(u: &teloxide::types::User) -> String {
    match &u.username {
        Some(un) if !un.trim().is_empty() => format!("@{un}"),
        _ => user_display_name(u),
    }
}

fn format_user_label(u: &teloxide::types::User) -> String {
    match &u.username {
        Some(un) if !un.trim().is_empty() => format!("{} [@{un}]", user_display_name(u)),
        _ => user_display_name(u),
    }
}
