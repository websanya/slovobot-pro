#[allow(unused_imports)]
use super::*;

use chrono::{DateTime, NaiveDate, Utc};

use crate::bot::schedulers::MIN_DAILY_SUMMARY_MESSAGES;
use crate::features::ai_summary::SavedDailySummary;

#[cfg(feature = "stats")]
pub(super) async fn resolve_chat_activity_rank(state: &AppState, chat_id: i64) -> AppResult<i64> {
    state.analytics().chat_activity_rank(chat_id).await
}

#[cfg(feature = "stats")]
async fn build_group_me_html(
    state: &AppState,
    chat_id: i64,
    user_id: i64,
    display_name: &str,
    stat: &db_stats::UserChatStatSummary,
) -> String {
    let mut html = format_user_chat_me(display_name, stat, &state.bot_username);
    if let Ok(Some(prof)) =
        crate::db::profanity::get_user_profanity_profile(state.db.pool(), chat_id, user_id).await
    {
        let tier = crate::db::profanity::profanity_tier_ru(prof.swear_pct);
        let rank = prof
            .rank_by_count
            .map(|r| format!(" · #{r} по количеству"))
            .unwrap_or_default();
        let clean = match prof.clean_days {
            Some(0) => "сегодня уже ругались".to_owned(),
            Some(d) => format!("чистый {d} дн."),
            None => "ни одного мата".to_owned(),
        };
        html.push_str(&format!(
            "\n\n🤬 <b>Мат:</b> {} ({:.1}% слов{rank}) · <b>{tier}</b>\n\
             Комбо: {} за сообщение · <i>{clean}</i>",
            crate::features::text::format_number(prof.swear_count),
            prof.swear_pct,
            prof.max_swear_in_msg
        ));
    }
    if let Err(err) = state
        .sync_user_achievements_debounced(chat_id, user_id)
        .await
    {
        tracing::warn!(chat_id, user_id, error = %err, "achievements debounced sync failed in /me");
    }
    match crate::db::achievements::load_user_unlocked_badges(state.db.pool(), chat_id, user_id)
        .await
    {
        Ok(badges) => {
            let unique_count: std::collections::HashSet<&str> =
                badges.iter().map(|b| b.achievement_id.as_str()).collect();
            let top3 = crate::features::achievements::select_top_rare_badges(&badges, 3);
            html.push_str("\n\n");
            html.push_str(&crate::features::achievements::render_me_achievements_line(
                unique_count.len(),
                crate::features::achievements::ACHIEVEMENTS.len(),
                &top3,
            ));
        }
        Err(err) => {
            tracing::warn!(chat_id, user_id, error = %err, "failed loading achievements line for /me");
        }
    }
    html
}

#[cfg(feature = "stats")]
pub(super) async fn handle_me_command(
    bot: &AppBot,
    state: &AppState,
    msg: &Message,
) -> AppResult<()> {
    let chat_id = msg.chat.id;
    let thread_id = msg.thread_id;
    let Some(user) = msg.from.as_ref() else {
        return Ok(());
    };
    if !acquire_command_cooldown(bot, state, msg, BotCommand::Me).await? {
        return Ok(());
    }
    if is_group_chat(&msg.chat) {
        match db_stats::get_user_chat_stats(state.db.pool(), chat_id.0, user.id.0 as i64).await? {
            Some(stat) => {
                let html = build_group_me_html(
                    state,
                    chat_id.0,
                    user.id.0 as i64,
                    &user_display_name(user),
                    &stat,
                )
                .await;
                state.outbound.enqueue_markup_html(
                    bot,
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    html,
                    me_keyboard(state, chat_id.0, user.id.0 as i64, true),
                );
            }
            None => {
                state.outbound.enqueue_ephemeral_html(
                    bot,
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    "Информации о вашей активности в этом чате пока недостаточно. Напишите пару сообщений и попробуйте позже 🕓",
                );
            }
        }
    } else {
        let stat = db_stats::get_user_global_stats(state.db.pool(), user.id.0 as i64).await?;
        let html = format_user_dm_me(&user_display_name(user), &stat);
        #[cfg(feature = "renderer")]
        {
            if stat.total_messages > 0 {
                state.outbound.enqueue_markup_html(
                    bot,
                    state,
                    chat_id,
                    None,
                    Some(msg.id),
                    html,
                    me_card_keyboard(0, user.id.0 as i64),
                );
            } else {
                state
                    .outbound
                    .enqueue_html(bot, state, chat_id, None, Some(msg.id), html);
            }
        }
        #[cfg(not(feature = "renderer"))]
        {
            state
                .outbound
                .enqueue_html(bot, state, chat_id, None, Some(msg.id), html);
        }
    }
    Ok(())
}

#[cfg(feature = "stats")]
pub(super) fn stat_keyboard(active: StatsPeriod, members_view: bool) -> InlineKeyboardMarkup {
    let view_code = if members_view { "mb" } else { "ov" };
    let periods = [
        StatsPeriod::Today,
        StatsPeriod::Days7,
        StatsPeriod::Days30,
        StatsPeriod::All,
    ];
    let period_row = periods
        .into_iter()
        .map(|p| {
            let label = if p == active {
                format!("• {}", p.tab_label())
            } else {
                p.tab_label().to_owned()
            };
            InlineKeyboardButton::callback(label, format!("st:{}:{view_code}", p.as_code()))
        })
        .collect();
    let toggle_btn = if members_view {
        InlineKeyboardButton::callback("📊 Обзор чата", format!("st:{}:ov", active.as_code()))
    } else {
        InlineKeyboardButton::callback("👥 Топ участников", format!("st:{}:mb", active.as_code()))
    };
    InlineKeyboardMarkup::new(vec![period_row, vec![toggle_btn]])
}

#[cfg(feature = "stats")]
pub(super) fn top_words_keyboard(active: StatsPeriod) -> InlineKeyboardMarkup {
    let periods = [
        StatsPeriod::Today,
        StatsPeriod::Days7,
        StatsPeriod::Days30,
        StatsPeriod::All,
    ];
    let row: Vec<InlineKeyboardButton> = periods
        .into_iter()
        .map(|p| {
            let label = if p == active {
                format!("• {}", p.tab_label())
            } else {
                p.tab_label().to_owned()
            };
            InlineKeyboardButton::callback(label, format!("tp:{}", p.as_code()))
        })
        .collect();
    InlineKeyboardMarkup::new(vec![row])
}

#[cfg(feature = "stats")]
pub(super) fn me_keyboard(
    #[cfg_attr(not(feature = "miniapp"), allow(unused_variables))] state: &AppState,
    scope_chat_id: i64,
    user_id: i64,
    show_ach_button: bool,
) -> InlineKeyboardMarkup {
    let mut rows: Vec<Vec<InlineKeyboardButton>> = Vec::new();
    #[cfg(feature = "renderer")]
    rows.push(vec![InlineKeyboardButton::callback(
        "🖼 Карточка",
        format!("me_card:{scope_chat_id}:{user_id}"),
    )]);
    if show_ach_button && scope_chat_id < 0 {
        #[cfg(feature = "miniapp")]
        let ach_btn = {
            let webapp = &state.cfg.webapp;
            let short_name = webapp.short_name.trim();
            if webapp.enabled && !short_name.is_empty() {
                let secret = webapp.effective_secret(&state.cfg.telegram.token);
                let url = crate::webapp::build_direct_link(
                    &state.bot_username,
                    short_name,
                    &secret,
                    scope_chat_id,
                    crate::webapp::auth::LaunchTab::Achievements,
                );
                match reqwest::Url::parse(&url) {
                    Ok(parsed) => InlineKeyboardButton::url("🏆 Достижения", parsed),
                    Err(_) => InlineKeyboardButton::callback(
                        "🏆 Достижения",
                        format!("me_ach:{scope_chat_id}:{user_id}:list"),
                    ),
                }
            } else {
                InlineKeyboardButton::callback(
                    "🏆 Достижения",
                    format!("me_ach:{scope_chat_id}:{user_id}:list"),
                )
            }
        };
        #[cfg(not(feature = "miniapp"))]
        let ach_btn = InlineKeyboardButton::callback(
            "🏆 Достижения",
            format!("me_ach:{scope_chat_id}:{user_id}:list"),
        );
        rows.push(vec![ach_btn]);
    }
    InlineKeyboardMarkup::new(rows)
}

#[cfg(feature = "stats")]
pub(in crate::bot::handlers) async fn handle_me_ach_callback(
    bot: &AppBot,
    state: &AppState,
    q: &CallbackQuery,
) -> AppResult<()> {
    let Some(data) = q.data.as_deref() else {
        let _ = bot.answer_callback_query(q.id.clone()).await;
        return Ok(());
    };
    let Some(rest) = data.strip_prefix("me_ach:") else {
        let _ = bot.answer_callback_query(q.id.clone()).await;
        return Ok(());
    };
    let mut parts = rest.split(':');
    let (Some(c_raw), Some(u_raw), Some(mode)) = (parts.next(), parts.next(), parts.next()) else {
        let _ = bot.answer_callback_query(q.id.clone()).await;
        return Ok(());
    };
    let (Ok(chat_id), Ok(owner_uid)) = (c_raw.parse::<i64>(), u_raw.parse::<i64>()) else {
        let _ = bot.answer_callback_query(q.id.clone()).await;
        return Ok(());
    };
    if q.from.id.0 as i64 != owner_uid {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Это карточка другого участника. Откройте свои достижения командой /me.")
            .show_alert(true)
            .await;
        return Ok(());
    }
    let Some(msg) = q.message.as_ref().and_then(|m| m.regular_message()) else {
        let _ = bot.answer_callback_query(q.id.clone()).await;
        return Ok(());
    };
    if is_group_chat(&msg.chat) && msg.chat.id.0 != chat_id {
        let _ = bot.answer_callback_query(q.id.clone()).await;
        return Ok(());
    }

    let trigger_id = state.bot_message_triggers.get(&(chat_id, msg.id.0));
    match mode {
        "list" => {
            if let Err(err) = state
                .sync_user_achievements_debounced(chat_id, owner_uid)
                .await
            {
                tracing::warn!(chat_id, user_id = owner_uid, error = %err, "me_ach sync failed");
            }
            match crate::db::achievements::load_user_unlocked_badges(
                state.db.pool(),
                chat_id,
                owner_uid,
            )
            .await
            {
                Ok(badges) => {
                    let html = crate::features::achievements::render_me_achievements_list(
                        &badges,
                        crate::features::achievements::ACHIEVEMENTS.len(),
                    );
                    let mut kb =
                        InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::callback(
                            "📊 Статистика",
                            format!("me_ach:{chat_id}:{owner_uid}:stat"),
                        )]]);
                    if is_group_chat(&msg.chat) {
                        kb = crate::bot::telegram::append_delete_button(kb, owner_uid, trigger_id);
                    }
                    let _ = bot
                        .edit_message_text(msg.chat.id, msg.id, html)
                        .parse_mode(ParseMode::Html)
                        .reply_markup(kb)
                        .await;
                }
                Err(err) => {
                    tracing::warn!(chat_id, user_id = owner_uid, error = %err, "me_ach load badges failed");
                }
            }
        }
        "stat" => match db_stats::get_user_chat_stats(state.db.pool(), chat_id, owner_uid).await {
            Ok(Some(stat)) => {
                let html = build_group_me_html(
                    state,
                    chat_id,
                    owner_uid,
                    &user_display_name(&q.from),
                    &stat,
                )
                .await;
                let mut kb = me_keyboard(state, chat_id, owner_uid, true);
                if is_group_chat(&msg.chat) {
                    kb = crate::bot::telegram::append_delete_button(kb, owner_uid, trigger_id);
                }
                let _ = bot
                    .edit_message_text(msg.chat.id, msg.id, html)
                    .parse_mode(ParseMode::Html)
                    .reply_markup(kb)
                    .await;
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(chat_id, user_id = owner_uid, error = %err, "me_ach load stat failed");
            }
        },
        _ => {}
    }
    let _ = bot.answer_callback_query(q.id.clone()).await;
    Ok(())
}

#[cfg(all(feature = "stats", feature = "renderer"))]
pub(super) fn me_card_keyboard(scope_chat_id: i64, user_id: i64) -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::callback(
        "🖼 Карточка",
        format!("me_card:{scope_chat_id}:{user_id}"),
    )]])
}

#[cfg(feature = "stats")]
pub(in crate::bot::handlers) async fn handle_stat_callback(
    bot: &AppBot,
    state: &AppState,
    q: &CallbackQuery,
) -> AppResult<()> {
    let Some(msg) = q.regular_message() else {
        let _ = bot.answer_callback_query(q.id.clone()).await;
        return Ok(());
    };
    if !is_group_chat(&msg.chat) {
        let _ = bot.answer_callback_query(q.id.clone()).await;
        return Ok(());
    }
    let parts: Vec<&str> = q.data.as_deref().unwrap_or("").split(':').collect();
    let Some(period) = parts.get(1).and_then(|c| StatsPeriod::from_code(c)) else {
        let _ = bot.answer_callback_query(q.id.clone()).await;
        return Ok(());
    };
    let members_view = parts.get(2).copied() == Some("mb");
    let chat_id = msg.chat.id;
    let html = if members_view {
        let title = msg.chat.title().unwrap_or("Этот чат");
        let members =
            db_stats::get_chat_top_members(state.db.pool(), chat_id.0, period, 10).await?;
        format_chat_top_members(title, period, &members)
    } else {
        let rank = if period == StatsPeriod::All {
            Some(resolve_chat_activity_rank(state, chat_id.0).await?)
        } else {
            None
        };
        let summary =
            db_stats::get_chat_stats_for_period(state.db.pool(), chat_id.0, period, rank).await?;
        format_chat_stat_for_period(&summary, period)
    };
    let _ = bot
        .edit_message_text(chat_id, msg.id, html)
        .parse_mode(ParseMode::Html)
        .reply_markup(stat_keyboard(period, members_view))
        .await
        .inspect_err(|err| {
            if !matches!(
                err,
                teloxide::RequestError::Api(teloxide::ApiError::MessageNotModified)
            ) {
                state.metrics.record_telegram_error(err);
            }
        });
    let _ = bot.answer_callback_query(q.id.clone()).await;
    Ok(())
}

#[cfg(feature = "stats")]
pub(in crate::bot::handlers) async fn handle_top_callback(
    bot: &AppBot,
    state: &AppState,
    q: &CallbackQuery,
) -> AppResult<()> {
    let Some(msg) = q.regular_message() else {
        let _ = bot.answer_callback_query(q.id.clone()).await;
        return Ok(());
    };
    if !is_group_chat(&msg.chat) {
        let _ = bot.answer_callback_query(q.id.clone()).await;
        return Ok(());
    }
    let Some(period) = q
        .data
        .as_deref()
        .and_then(|d| d.strip_prefix("tp:"))
        .and_then(StatsPeriod::from_code)
    else {
        let _ = bot.answer_callback_query(q.id.clone()).await;
        return Ok(());
    };
    let chat_id = msg.chat.id;
    let archive_texts = state
        .chat_settings()
        .archive_texts_enabled(chat_id.0)
        .await
        .unwrap_or(true);
    let words = db_stats::get_chat_top_words_for_period(
        state.db.pool(),
        chat_id.0,
        period,
        state.cfg.analytics.min_word_len,
        20,
    )
    .await?;
    let title = format!("Топ-20 слов чата {}", msg.chat.title().unwrap_or(""));
    let html = format_top_words_for_period(&title, period, &words, archive_texts);
    let _ = bot
        .edit_message_text(chat_id, msg.id, html)
        .parse_mode(ParseMode::Html)
        .reply_markup(top_words_keyboard(period))
        .await
        .inspect_err(|err| {
            if !matches!(
                err,
                teloxide::RequestError::Api(teloxide::ApiError::MessageNotModified)
            ) {
                state.metrics.record_telegram_error(err);
            }
        });
    let _ = bot.answer_callback_query(q.id.clone()).await;
    Ok(())
}

#[cfg(all(feature = "stats", feature = "renderer"))]
pub(in crate::bot::handlers) async fn handle_me_card_callback(
    bot: &AppBot,
    state: &AppState,
    q: &CallbackQuery,
) -> AppResult<()> {
    let Some(msg) = q.regular_message() else {
        let _ = bot.answer_callback_query(q.id.clone()).await;
        return Ok(());
    };
    let parts: Vec<&str> = q.data.as_deref().unwrap_or("").split(':').collect();
    let (Some(scope_chat_id), Some(target_user_id)) = (
        parts.get(1).and_then(|v| v.parse::<i64>().ok()),
        parts.get(2).and_then(|v| v.parse::<i64>().ok()),
    ) else {
        let _ = bot.answer_callback_query(q.id.clone()).await;
        return Ok(());
    };

    let is_group = is_group_chat(&msg.chat);
    if is_group && scope_chat_id != msg.chat.id.0 {
        let _ = bot.answer_callback_query(q.id.clone()).await;
        return Ok(());
    }
    if !is_group && (scope_chat_id != 0 || target_user_id != q.from.id.0 as i64) {
        let _ = bot.answer_callback_query(q.id.clone()).await;
        return Ok(());
    }

    let display_name = if target_user_id == q.from.id.0 as i64 {
        user_display_name(&q.from)
    } else {
        let users = archive::get_users_map(state.db.pool(), &[target_user_id])
            .await
            .unwrap_or_default();
        users
            .get(&target_user_id)
            .map(|u| u.display_name().replace('@', "＠"))
            .unwrap_or_else(|| format!("id:{target_user_id}"))
    };

    let card_input = if is_group {
        let Some(stat) =
            db_stats::get_user_chat_stats(state.db.pool(), scope_chat_id, target_user_id).await?
        else {
            let _ = bot
                .answer_callback_query(q.id.clone())
                .text("Недостаточно данных для карточки статистики.")
                .show_alert(true)
                .await;
            return Ok(());
        };
        let avatar_rgba = crate::bot::avatar::fetch_user_avatar(bot, state, target_user_id).await;
        let share_pct = if stat.chat_messages > 0 {
            ((stat.user_messages as f64 / stat.chat_messages as f64) * 100.0).round() as i64
        } else {
            0
        };
        let top_word = stat
            .top_words
            .first()
            .map(|w| {
                format!(
                    "{} ({})",
                    crate::features::text::capitalize_first(&w.word),
                    crate::features::text::format_number(w.cnt)
                )
            })
            .unwrap_or_else(|| "Пока нет".to_owned());
        let fav_clean = crate::features::stats::favorite_media_label(&stat)
            .trim_end_matches(|c: char| !c.is_alphabetic() && !c.is_ascii_alphanumeric())
            .trim()
            .to_owned();
        crate::render::StatCardInput {
            user_id: target_user_id,
            display_name,
            subtitle: msg.chat.title().unwrap_or("Статистика в чате").to_owned(),
            avatar_rgba,
            metrics: vec![
                (
                    "Сообщений в чате".to_owned(),
                    format!(
                        "{} ({share_pct}%)",
                        crate::features::text::format_number(stat.user_messages)
                    ),
                ),
                (
                    "Словарный запас".to_owned(),
                    format!(
                        "{} {}",
                        crate::features::text::format_number(stat.lexicon_size),
                        crate::features::text::plural_ru(
                            stat.lexicon_size,
                            "слово",
                            "слова",
                            "слов"
                        )
                    ),
                ),
                (
                    "Любимый формат".to_owned(),
                    if fav_clean.is_empty() {
                        "Текст".to_owned()
                    } else {
                        fav_clean
                    },
                ),
                ("Главное слово".to_owned(), top_word),
            ],
            pills_caption: None,
            top_words: stat
                .top_words
                .iter()
                .map(|w| crate::features::text::capitalize_first(&w.word))
                .collect(),
        }
    } else {
        let stat = db_stats::get_user_global_stats(state.db.pool(), target_user_id).await?;
        let avatar_rgba = crate::bot::avatar::fetch_user_avatar(bot, state, target_user_id).await;
        let avg_words = if stat.total_messages > 0 {
            stat.total_words / stat.total_messages
        } else {
            0
        };
        let top_word = stat
            .top_words
            .first()
            .map(|w| {
                format!(
                    "{} ({})",
                    crate::features::text::capitalize_first(&w.word),
                    crate::features::text::format_number(w.cnt)
                )
            })
            .unwrap_or_else(|| "Пока нет".to_owned());
        crate::render::StatCardInput {
            user_id: target_user_id,
            display_name,
            subtitle: format!(
                "Общая статистика ({} {})",
                stat.common_chats,
                crate::features::text::plural_ru(stat.common_chats, "чат", "чата", "чатов")
            ),
            avatar_rgba,
            metrics: vec![
                (
                    "Всего сообщений".to_owned(),
                    crate::features::text::format_number(stat.total_messages),
                ),
                (
                    "Словарный запас".to_owned(),
                    format!(
                        "{} {}",
                        crate::features::text::format_number(stat.lexicon_size),
                        crate::features::text::plural_ru(
                            stat.lexicon_size,
                            "слово",
                            "слова",
                            "слов"
                        )
                    ),
                ),
                (
                    "Средняя длина".to_owned(),
                    format!("{avg_words} слов/сообщ."),
                ),
                ("Главное слово".to_owned(), top_word),
            ],
            pills_caption: None,
            top_words: stat
                .top_words
                .iter()
                .map(|w| crate::features::text::capitalize_first(&w.word))
                .collect(),
        }
    };

    let png = {
        let Ok(_permit) = state.renderer.try_admit() else {
            let _ = bot
                .answer_callback_query(q.id.clone())
                .text("Рендерер занят, попробуйте через пару секунд.")
                .await;
            return Ok(());
        };
        let _ = bot.answer_callback_query(q.id.clone()).await;
        state.renderer.render_stat_card(card_input).await?
    };
    let markup = if is_group {
        Some(crate::bot::telegram::delete_button_markup(
            q.from.id.0 as i64,
            None,
        ))
    } else {
        None
    };
    let sent = crate::bot::telegram::send_png_photo_with_markup(
        bot,
        &state.metrics,
        msg.chat.id,
        msg.thread_id,
        Some(msg.id),
        png,
        markup,
    )
    .await?;
    if is_group {
        crate::bot::telegram::record_bot_message_owner(
            state,
            msg.chat.id,
            sent.id,
            Some(q.from.id.0 as i64),
        );
        let _ = crate::bot::telegram::schedule_content_message_cleanup(
            bot,
            state,
            msg.chat.id,
            sent.id,
            None,
            Some(sent.id),
        )
        .await;
    }
    Ok(())
}

pub(super) async fn handle_app_command(
    bot: &AppBot,
    state: &AppState,
    msg: &Message,
) -> AppResult<()> {
    let chat_id = msg.chat.id;
    let thread_id = msg.thread_id;

    #[cfg(not(feature = "miniapp"))]
    {
        state.outbound.enqueue_ephemeral_html(
            bot,
            state,
            chat_id,
            thread_id,
            Some(msg.id),
            "Модуль Mini App отключен в этой сборке бота.",
        );
        Ok(())
    }

    #[cfg(feature = "miniapp")]
    {
        if !state.cfg.webapp.enabled {
            state.outbound.enqueue_ephemeral_html(
                bot,
                state,
                chat_id,
                thread_id,
                Some(msg.id),
                "Mini App сейчас не включен на сервере (нужен <code>WEBAPP_ENABLED=true</code> и домен с HTTPS).",
            );
            return Ok(());
        }
        let secret = state.cfg.webapp.effective_secret(&state.cfg.telegram.token);
        let short_name = state.cfg.webapp.short_name.trim();
        let url_str = if is_group_chat(&msg.chat) {
            crate::webapp::build_direct_link(
                &state.bot_username,
                short_name,
                &secret,
                chat_id.0,
                crate::webapp::auth::LaunchTab::Hub,
            )
        } else {
            format!("https://t.me/{}/{short_name}", state.bot_username)
        };
        let Ok(url) = url::Url::parse(&url_str) else {
            return Ok(());
        };
        let kb = teloxide::types::InlineKeyboardMarkup::new(vec![vec![
            teloxide::types::InlineKeyboardButton::url("🚀 Открыть Словобот App", url.clone()),
        ]]);
        let html = if is_group_chat(&msg.chat) {
            "🚀 <b>Словобот App</b>\n\n\
             Откройте приложение поверх чата: сводка дня, статистика, игры, стикерпаки, приватность и настройки."
        } else {
            "🚀 <b>Словобот App</b>\n\n\
             Выберите любой из ваших чатов внутри приложения."
        };
        if let Some(user) = msg.from.as_ref()
            && is_group_chat(&msg.chat)
        {
            let share_id = crate::bot::telegram::create_shareable_snapshot(
                state,
                chat_id,
                user.id.0,
                &user.first_name,
                html,
                None,
            );
            let kb_with_share = teloxide::types::InlineKeyboardMarkup::new(vec![
                vec![teloxide::types::InlineKeyboardButton::url(
                    "🚀 Открыть Словобот App",
                    url.clone(),
                )],
                vec![crate::bot::telegram::share_to_chat_button(&share_id)],
            ]);
            match crate::bot::telegram::send_user_only_html(
                bot,
                state,
                chat_id,
                thread_id,
                user.id.0,
                html,
                Some(kb_with_share),
            )
            .await
            {
                Ok(Some(id)) => {
                    crate::bot::telegram::set_share_snapshot_ephemeral_id(
                        state,
                        &share_id,
                        tg_raw::EphemeralMessageId(id.0),
                    );
                    let _ = crate::bot::telegram::schedule_trigger_cleanup(
                        bot,
                        state,
                        chat_id,
                        None,
                        Some(msg.id),
                        std::time::Duration::from_secs(
                            crate::bot::telegram::TRIGGER_CLEANUP_DELAY_SECS as u64,
                        ),
                    )
                    .await;
                    return Ok(());
                }
                Ok(None) => {
                    state.share_snapshots.remove(&share_id);
                }
                Err(err) => {
                    tracing::warn!(chat_id = chat_id.0, error = %err, "ephemeral /app delivery failed");
                    state.share_snapshots.remove(&share_id);
                    return Ok(());
                }
            }
        }
        state.outbound.enqueue_ephemeral_markup_html(
            bot,
            state,
            chat_id,
            thread_id,
            Some(msg.id),
            html.to_owned(),
            kb,
        );
        Ok(())
    }
}

/// Локальное время выхода вечерней сводки (21:55) в минутах от полуночи.
const SUMMARY_CUTOFF_MINUTES: i32 = 21 * 60 + 55;
/// До этого времени (22:10) отправленная в работу сводка считается собирающейся.
const SUMMARY_GENERATION_END_MINUTES: i32 = 22 * 60 + 10;

/// Настройки сводки и локальное время чата, вычисленные в PostgreSQL.
#[derive(Debug, Clone, sqlx::FromRow)]
struct SummaryChatContext {
    enabled: bool,
    last_sent_date: Option<NaiveDate>,
    module_stats: bool,
    tz_name: String,
    local_date: NaiveDate,
    local_hour: i32,
    local_minute: i32,
    day_start_utc: DateTime<Utc>,
    day_end_utc: DateTime<Utc>,
}

impl SummaryChatContext {
    fn local_minutes(&self) -> i32 {
        self.local_hour * 60 + self.local_minute
    }

    fn days_since(&self, date: NaiveDate) -> i64 {
        (self.local_date - date).num_days()
    }
}

async fn load_summary_chat_context(
    pool: &sqlx::PgPool,
    chat_id: i64,
    now: DateTime<Utc>,
) -> AppResult<SummaryChatContext> {
    let ctx = sqlx::query_as::<_, SummaryChatContext>(
        r#"
        WITH valid_tz AS (
            SELECT name FROM pg_timezone_names
        ),
        settings AS (
            SELECT
                COALESCE(c.daily_summary_enabled, TRUE) AS enabled,
                c.daily_summary_last_sent_date AS last_sent_date,
                c.daily_summary_last_cutoff_at AS last_cutoff_at,
                COALESCE(c.module_stats, TRUE) AS module_stats,
                COALESCE(vt.name, 'Europe/Moscow') AS tz_name
            FROM (SELECT 1) AS _one
            LEFT JOIN chats c ON c.chat_id = $1
            LEFT JOIN daily_game_settings dgs ON dgs.chat_id = $1
            LEFT JOIN valid_tz vt ON vt.name = dgs.timezone
        ),
        localized AS (
            SELECT
                s.*,
                ($2::timestamptz AT TIME ZONE s.tz_name) AS local_ts,
                ((($2::timestamptz AT TIME ZONE s.tz_name)::date::timestamp + INTERVAL '21 hours 55 minutes')
                    AT TIME ZONE s.tz_name) AS today_cutoff_utc
            FROM settings s
        )
        SELECT
            enabled,
            last_sent_date,
            module_stats,
            tz_name,
            local_ts::date AS local_date,
            EXTRACT(HOUR FROM local_ts)::int4 AS local_hour,
            EXTRACT(MINUTE FROM local_ts)::int4 AS local_minute,
            CASE
                WHEN last_cutoff_at IS NOT NULL
                     AND last_cutoff_at < today_cutoff_utc
                     AND (last_sent_date IS NULL OR last_sent_date <= (last_cutoff_at AT TIME ZONE tz_name)::date)
                    THEN GREATEST(last_cutoff_at, today_cutoff_utc - INTERVAL '48 hours')
                ELSE today_cutoff_utc - INTERVAL '24 hours'
            END AS day_start_utc,
            LEAST($2::timestamptz + INTERVAL '1 millisecond', today_cutoff_utc) AS day_end_utc
        FROM localized
        "#,
    )
    .bind(chat_id)
    .bind(now)
    .fetch_one(pool)
    .await?;
    tracing::debug!(
        chat_id,
        enabled = ctx.enabled,
        module_stats = ctx.module_stats,
        tz_name = %ctx.tz_name,
        local_date = %ctx.local_date,
        "summary chat context resolved"
    );
    Ok(ctx)
}

async fn count_summary_messages(
    pool: &sqlx::PgPool,
    chat_id: i64,
    ctx: &SummaryChatContext,
) -> AppResult<i64> {
    let count = crate::bot::schedulers::count_report_messages(
        pool,
        chat_id,
        ctx.day_start_utc,
        ctx.day_end_utc,
        ctx.module_stats,
    )
    .await?;
    Ok(count)
}

fn summary_tz_label(tz_name: &str) -> String {
    crate::features::daily_games::format_timezone_label(tz_name)
}

fn format_summary_countdown(local_hour: i32, local_minute: i32) -> String {
    let remaining = (SUMMARY_CUTOFF_MINUTES - (local_hour * 60 + local_minute)).max(1);
    match (remaining / 60, remaining % 60) {
        (0, m) => format!("{m} мин"),
        (h, 0) => format!("{h} ч"),
        (h, m) => format!("{h} ч {m} мин"),
    }
}

fn summary_availability_line(ctx: &SummaryChatContext, daily_msgs: i64) -> String {
    if !ctx.enabled {
        return "Автоматические вечерние сводки выключены в /settings, поэтому выпуск за сегодня не запланирован."
            .to_owned();
    }
    let tz_label = summary_tz_label(&ctx.tz_name);
    let local_mins = ctx.local_minutes();
    let enough_msgs = daily_msgs >= MIN_DAILY_SUMMARY_MESSAGES;
    if local_mins < SUMMARY_CUTOFF_MINUTES {
        let countdown = format_summary_countdown(ctx.local_hour, ctx.local_minute);
        return if enough_msgs {
            format!(
                "Сводка за сегодня будет доступна после <b>21:55</b> ({tz_label}), через {countdown}."
            )
        } else {
            format!(
                "Сводка за сегодня будет доступна после <b>21:55</b> ({tz_label}), через {countdown} (нужно от {MIN_DAILY_SUMMARY_MESSAGES} сообщений за день, пока {daily_msgs})."
            )
        };
    }
    if !enough_msgs {
        return format!(
            "Сегодня в 21:55 ({tz_label}) сводка не собралась, так как за день меньше {MIN_DAILY_SUMMARY_MESSAGES} сообщений (сейчас {daily_msgs}). Следующий выпуск будет доступен завтра после <b>21:55</b> ({tz_label})."
        );
    }
    if ctx.last_sent_date == Some(ctx.local_date) && local_mins < SUMMARY_GENERATION_END_MINUTES {
        "Сводка за сегодня уже собирается и появится через 1-2 минуты.".to_owned()
    } else {
        format!(
            "Сводка за сегодня еще не вышла. Если генерация не завершится в ближайшие минуты, следующий выпуск будет завтра после <b>21:55</b> ({tz_label})."
        )
    }
}

/// Возвращает текст запроса подтверждения и подпись кнопки показа.
fn summary_gate_prompt_and_label(
    ctx: &SummaryChatContext,
    saved_date: NaiveDate,
    daily_msgs: i64,
) -> (String, String) {
    let date_label = saved_date.format("%d.%m.%Y");
    let days_ago = ctx.days_since(saved_date);
    let show_label = if days_ago == 1 {
        "📖 Показать за вчера".to_owned()
    } else {
        format!("📖 Показать за {}", saved_date.format("%d.%m"))
    };
    let question = if days_ago == 1 {
        format!("Показать сводку за вчера ({date_label})?")
    } else if days_ago >= 2 && ctx.enabled {
        format!("За вчера сохраненной сводки нет. Показать последний выпуск за {date_label}?")
    } else if days_ago >= 2 {
        format!("Показать последний выпуск за {date_label}?")
    } else {
        format!("Показать сохраненный выпуск за {date_label}?")
    };
    let prompt = format!(
        "ℹ️ <b>Сводка за сегодня еще не готова</b>\n{}\n\n{question}",
        summary_availability_line(ctx, daily_msgs)
    );
    (prompt, show_label)
}

/// Заголовок без обратного отсчета для снимка публикации в чат.
fn summary_static_header(ctx: &SummaryChatContext, saved_date: NaiveDate) -> String {
    let date_label = saved_date.format("%d.%m.%Y");
    match (ctx.days_since(saved_date), ctx.enabled) {
        (0, true) => format!("<i>Сводка за сегодня ({date_label})</i>\n\n"),
        (0, false) => format!(
            "<i>Автосаммари выключено в /settings. Сводка за сегодня ({date_label})</i>\n\n"
        ),
        (1, true) => format!("<i>Сводка за вчера ({date_label})</i>\n\n"),
        (1, false) => {
            format!("<i>Автосаммари выключено в /settings. Сводка за вчера ({date_label})</i>\n\n")
        }
        (_, true) => format!("<i>Сводка за {date_label}</i>\n\n"),
        (_, false) => format!(
            "<i>Автосаммари выключено в /settings. Последняя сводка за {date_label}</i>\n\n"
        ),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SummaryGateAction {
    Show { owner_uid: u64, date: NaiveDate },
    Hide { owner_uid: u64 },
}

/// Разбирает `sum:show:{uid}:{YYYYMMDD}` и `sum:hide:{uid}`.
/// Нулевой `uid` разбирается, но отклоняется при проверке владельца.
fn parse_summary_callback(data: &str) -> Option<SummaryGateAction> {
    let is_digits = |raw: &str| !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit());
    let mut parts = data.strip_prefix("sum:")?.split(':');
    let verb = parts.next()?;
    let owner_uid = parts
        .next()
        .filter(|raw| is_digits(raw))?
        .parse::<u64>()
        .ok()?;
    let action = match verb {
        "show" => {
            let ymd = parts
                .next()
                .filter(|raw| raw.len() == 8 && is_digits(raw))?;
            let date = NaiveDate::parse_from_str(ymd, "%Y%m%d").ok()?;
            SummaryGateAction::Show { owner_uid, date }
        }
        "hide" => SummaryGateAction::Hide { owner_uid },
        _ => return None,
    };
    parts.next().is_none().then_some(action)
}

fn summary_gate_keyboard(
    caller_uid: u64,
    saved_date: NaiveDate,
    show_label: String,
) -> teloxide::types::InlineKeyboardMarkup {
    use teloxide::types::{InlineKeyboardButton, InlineKeyboardMarkup};

    let ymd = saved_date.format("%Y%m%d");
    InlineKeyboardMarkup::new(vec![vec![
        InlineKeyboardButton::callback(show_label, format!("sum:show:{caller_uid}:{ymd}")),
        InlineKeyboardButton::callback("Скрыть", format!("sum:hide:{caller_uid}")),
    ]])
}

async fn schedule_summary_trigger_cleanup(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    trigger_msg_id: teloxide::types::MessageId,
) {
    let _ = crate::bot::telegram::schedule_trigger_cleanup(
        bot,
        state,
        chat_id,
        None,
        Some(trigger_msg_id),
        Duration::from_secs(crate::bot::telegram::TRIGGER_CLEANUP_DELAY_SECS as u64),
    )
    .await;
}

/// Отправляет эфемерный ответ автору команды.
/// `false` означает, что нужен публичный fallback. При временной ошибке возвращает `true`,
/// чтобы личный ответ не утек в чат.
async fn send_summary_notice(
    bot: &AppBot,
    state: &AppState,
    msg: &Message,
    html: &str,
    markup: Option<teloxide::types::InlineKeyboardMarkup>,
) -> bool {
    let chat_id = msg.chat.id;
    let Some(user) = msg.from.as_ref().filter(|_| msg.sender_chat.is_none()) else {
        return false;
    };
    match crate::bot::telegram::send_user_only_html(
        bot,
        state,
        chat_id,
        msg.thread_id,
        user.id.0,
        html,
        markup,
    )
    .await
    {
        Ok(Some(_)) => {
            schedule_summary_trigger_cleanup(bot, state, chat_id, msg.id).await;
            true
        }
        Ok(None) => false,
        Err(err) => {
            tracing::warn!(chat_id = chat_id.0, error = %err, "ephemeral /summary notice failed");
            true
        }
    }
}

pub(super) async fn handle_summary_command(
    bot: &AppBot,
    state: &AppState,
    msg: &Message,
) -> AppResult<()> {
    let chat_id = msg.chat.id;
    let thread_id = msg.thread_id;
    if !is_group_chat(&msg.chat) {
        state.outbound.enqueue_ephemeral_html(
            bot,
            state,
            chat_id,
            thread_id,
            Some(msg.id),
            "Команда /summary работает в групповых чатах и показывает последнее вечернее саммари."
                .to_owned(),
        );
        return Ok(());
    }

    let pool = state.db.pool();
    let ctx = load_summary_chat_context(pool, chat_id.0, Utc::now()).await?;
    let saved = crate::features::ai_summary::load_latest_daily_summary(pool, chat_id.0).await?;
    let Some(saved) = saved else {
        let notice = if ctx.enabled {
            let daily_msgs = count_summary_messages(pool, chat_id.0, &ctx).await?;
            format!(
                "Сохраненных сводок пока нет. {}",
                summary_availability_line(&ctx, daily_msgs)
            )
        } else {
            "Вечерние сводки выключены в /settings, сохраненных выпусков пока нет.".to_owned()
        };
        if !send_summary_notice(bot, state, msg, &notice, None).await {
            state.outbound.enqueue_ephemeral_html(
                bot,
                state,
                chat_id,
                thread_id,
                Some(msg.id),
                notice,
            );
        }
        return Ok(());
    };

    let personal_caller = msg.from.as_ref().filter(|_| msg.sender_chat.is_none());
    if saved.summary_date == ctx.local_date || personal_caller.is_none() {
        let header = summary_static_header(&ctx, saved.summary_date);
        return deliver_saved_summary(
            bot,
            state,
            chat_id,
            thread_id,
            Some(msg.id),
            personal_caller,
            &header,
            &saved,
        )
        .await;
    }

    let daily_msgs = count_summary_messages(pool, chat_id.0, &ctx).await?;
    let (prompt_html, show_label) =
        summary_gate_prompt_and_label(&ctx, saved.summary_date, daily_msgs);
    let caller_uid = personal_caller.map_or(0, |u| u.id.0);
    let gate_kb = summary_gate_keyboard(caller_uid, saved.summary_date, show_label);
    if !send_summary_notice(bot, state, msg, &prompt_html, Some(gate_kb.clone())).await {
        state.outbound.enqueue_ephemeral_markup_html(
            bot,
            state,
            chat_id,
            thread_id,
            Some(msg.id),
            prompt_html,
            gate_kb,
        );
    }
    Ok(())
}

/// Доставляет сохраненную сводку автору запроса эфемерно, а без прав администратора публично.
#[allow(clippy::too_many_arguments)]
async fn deliver_saved_summary(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    thread_id: Option<teloxide::types::ThreadId>,
    trigger_msg_id: Option<teloxide::types::MessageId>,
    user: Option<&teloxide::types::User>,
    header: &str,
    saved: &SavedDailySummary,
) -> AppResult<()> {
    let full_html = format!("{header}{}", saved.html);
    let chunks = crate::bot::telegram::split_telegram_html(
        &full_html,
        crate::bot::telegram::MAX_TELEGRAM_HTML_UTF16,
    );

    if let Some(user) = user {
        let share_id = crate::bot::telegram::create_shareable_snapshot(
            state,
            chat_id,
            user.id.0,
            &user.first_name,
            header,
            Some(saved),
        );
        let kb = teloxide::types::InlineKeyboardMarkup::new(vec![vec![
            crate::bot::telegram::share_to_chat_button(&share_id),
        ]]);
        let total_chunks = chunks.len();
        let mut all_ok = total_chunks > 0;
        let mut any_sent = false;
        let mut transport_err = false;
        for (idx, chunk) in chunks.iter().enumerate() {
            let chunk_kb = if idx + 1 == total_chunks {
                Some(kb.clone())
            } else {
                None
            };
            match crate::bot::telegram::send_user_only_html(
                bot, state, chat_id, thread_id, user.id.0, chunk, chunk_kb,
            )
            .await
            {
                Ok(Some(id)) => {
                    any_sent = true;
                    if idx + 1 == total_chunks {
                        crate::bot::telegram::set_share_snapshot_ephemeral_id(
                            state,
                            &share_id,
                            tg_raw::EphemeralMessageId(id.0),
                        );
                    }
                }
                Ok(None) => {
                    state.share_snapshots.remove(&share_id);
                    all_ok = false;
                    break;
                }
                Err(err) => {
                    tracing::warn!(chat_id = chat_id.0, error = %err, "ephemeral /summary delivery failed");
                    state.share_snapshots.remove(&share_id);
                    all_ok = false;
                    transport_err = true;
                    break;
                }
            }
        }
        if all_ok || any_sent || transport_err {
            if all_ok && let Some(trigger_id) = trigger_msg_id {
                schedule_summary_trigger_cleanup(bot, state, chat_id, trigger_id).await;
            }
            return Ok(());
        }
    }

    if let Err(err) = crate::bot::telegram::send_content_html(
        bot,
        state,
        chat_id,
        thread_id,
        trigger_msg_id,
        &full_html,
    )
    .await
    {
        tracing::warn!(chat_id = chat_id.0, error = %err, "public /summary fallback send failed");
    }
    Ok(())
}

/// Удаляет запрос подтверждения (сначала как эфемерный, затем как обычное сообщение).
async fn delete_summary_gate_prompt(
    bot: &AppBot,
    state: &AppState,
    msg: &Message,
    user_id: UserId,
) {
    use tg_raw::BotApi10Ext as _;

    if msg.chat.id.0 < 0 {
        match bot
            .delete_ephemeral_message(msg.chat.id, user_id, tg_raw::EphemeralMessageId(msg.id.0))
            .timeout(Duration::from_secs(5))
            .await
        {
            Ok(_) => {
                let _ =
                    crate::bot::telegram::cancel_message_cleanup(state, msg.chat.id, msg.id).await;
                return;
            }
            Err(err) if matches!(err.request_error, teloxide::RequestError::Api(_)) => {}
            Err(_) => return,
        }
    }
    if bot.delete_message(msg.chat.id, msg.id).await.is_ok() {
        let _ = crate::bot::telegram::cancel_message_cleanup(state, msg.chat.id, msg.id).await;
    }
}

/// Обрабатывает кнопки подтверждения `/summary` (`sum:show` и `sum:hide`).
pub(in crate::bot::handlers) async fn handle_summary_callback(
    bot: &AppBot,
    state: &AppState,
    q: &CallbackQuery,
) -> AppResult<()> {
    use teloxide::payloads::AnswerCallbackQuerySetters as _;

    let action = q.data.as_deref().and_then(parse_summary_callback);
    let (Some(action), Some(msg)) = (action, q.regular_message()) else {
        let _ = bot.answer_callback_query(q.id.clone()).await;
        return Ok(());
    };
    let owner_uid = match action {
        SummaryGateAction::Show { owner_uid, .. } | SummaryGateAction::Hide { owner_uid } => {
            owner_uid
        }
    };
    if owner_uid == 0 || q.from.id.0 != owner_uid {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Эта кнопка открыта только автору запроса. Вызовите /summary.")
            .show_alert(true)
            .await;
        return Ok(());
    }

    if let Some(kb) = msg.reply_markup() {
        let data = q.data.as_deref().unwrap_or("");
        let has_button = kb.inline_keyboard.iter().flatten().any(|button| {
            matches!(
                &button.kind,
                teloxide::types::InlineKeyboardButtonKind::CallbackData(cb) if cb == data
            )
        });
        if !has_button {
            let _ = bot.answer_callback_query(q.id.clone()).await;
            return Ok(());
        }
    }

    let SummaryGateAction::Show { date, .. } = action else {
        delete_summary_gate_prompt(bot, state, msg, q.from.id).await;
        let _ = bot.answer_callback_query(q.id.clone()).await;
        return Ok(());
    };

    let chat_id = msg.chat.id;
    let pool = state.db.pool();
    let saved =
        crate::features::ai_summary::load_daily_summary_for_date(pool, chat_id.0, date).await?;
    let Some(saved) = saved else {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Эта сводка уже удалена. Вызовите /summary еще раз.")
            .show_alert(true)
            .await;
        delete_summary_gate_prompt(bot, state, msg, q.from.id).await;
        return Ok(());
    };
    let ctx = load_summary_chat_context(pool, chat_id.0, Utc::now()).await?;
    let header = summary_static_header(&ctx, saved.summary_date);
    let _ = bot.answer_callback_query(q.id.clone()).await;
    let delivered = deliver_saved_summary(
        bot,
        state,
        chat_id,
        msg.thread_id,
        None,
        Some(&q.from),
        &header,
        &saved,
    )
    .await;
    delete_summary_gate_prompt(bot, state, msg, q.from.id).await;
    delivered
}

#[cfg(test)]
mod summary_tests {
    use super::*;

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).expect("valid test date")
    }

    fn ctx_at(local_hour: i32, local_minute: i32) -> SummaryChatContext {
        SummaryChatContext {
            enabled: true,
            last_sent_date: None,
            module_stats: true,
            tz_name: "Asia/Yekaterinburg".to_owned(),
            local_date: date(2027, 1, 2),
            local_hour,
            local_minute,
            day_start_utc: DateTime::<Utc>::default(),
            day_end_utc: DateTime::<Utc>::default(),
        }
    }

    #[test]
    fn summary_countdown_formats_hours_and_minutes() {
        assert_eq!(format_summary_countdown(19, 40), "2 ч 15 мин");
        assert_eq!(format_summary_countdown(20, 55), "1 ч");
        assert_eq!(format_summary_countdown(21, 0), "55 мин");
        assert_eq!(format_summary_countdown(21, 54), "1 мин");
        assert_eq!(format_summary_countdown(23, 0), "1 мин");
    }

    #[test]
    fn summary_callback_parser_is_strict() {
        assert_eq!(
            parse_summary_callback("sum:show:123:20270101"),
            Some(SummaryGateAction::Show {
                owner_uid: 123,
                date: date(2027, 1, 1),
            })
        );
        assert_eq!(
            parse_summary_callback("sum:hide:123"),
            Some(SummaryGateAction::Hide { owner_uid: 123 })
        );
        assert_eq!(
            parse_summary_callback("sum:hide:0"),
            Some(SummaryGateAction::Hide { owner_uid: 0 })
        );
        for bad in [
            "",
            "sum",
            "sum:show",
            "sum:show:123",
            "sum:show:abc:20270101",
            "sum:show:-1:20270101",
            "sum:show:+1:20270101",
            "sum:show:123:20271301",
            "sum:show:123:2027011",
            "sum:show:123:202701011",
            "sum:show:123:+2027011",
            "sum:show:123:20270101:x",
            "sum:hide:",
            "sum:hide:123:x",
            "sum:drop:123",
            "sh:show:123:20270101",
        ] {
            assert_eq!(parse_summary_callback(bad), None, "{bad}");
        }
    }

    #[test]
    fn summary_gate_callback_data_fits_telegram_limit() {
        let kb = summary_gate_keyboard(u64::MAX, date(2027, 1, 1), "Показать".to_owned());
        let mut count = 0;
        for button in kb.inline_keyboard.iter().flatten() {
            let teloxide::types::InlineKeyboardButtonKind::CallbackData(data) = &button.kind else {
                panic!("summary gate must use callback buttons");
            };
            assert!(data.len() <= 64, "{data}");
            assert!(parse_summary_callback(data).is_some(), "{data}");
            count += 1;
        }
        assert_eq!(count, 2);
    }

    #[test]
    fn summary_gate_prompt_covers_all_states() {
        let yesterday = date(2027, 1, 1);

        let (prompt, label) = summary_gate_prompt_and_label(&ctx_at(19, 40), yesterday, 3);
        assert_eq!(label, "📖 Показать за вчера");
        assert!(prompt.contains("через 2 ч 15 мин (нужно от 5 сообщений за день, пока 3)."));
        assert!(prompt.ends_with("Показать сводку за вчера (01.01.2027)?"));

        let (prompt, _) = summary_gate_prompt_and_label(&ctx_at(19, 40), yesterday, 5);
        assert!(prompt.contains("через 2 ч 15 мин."));
        assert!(!prompt.contains("нужно от"));

        let mut generating = ctx_at(21, 56);
        generating.last_sent_date = Some(generating.local_date);
        let (prompt, _) = summary_gate_prompt_and_label(&generating, yesterday, 10);
        assert!(prompt.contains("уже собирается"));

        generating.local_hour = 22;
        generating.local_minute = 10;
        let (prompt, _) = summary_gate_prompt_and_label(&generating, yesterday, 10);
        assert!(prompt.contains("еще не вышла"));
        assert!(prompt.contains("завтра после"));

        let (prompt, _) = summary_gate_prompt_and_label(&ctx_at(21, 55), yesterday, 2);
        assert!(prompt.contains("сводка не собралась"));
        assert!(prompt.contains("(сейчас 2)"));

        let mut disabled = ctx_at(12, 0);
        disabled.enabled = false;
        let (prompt, _) = summary_gate_prompt_and_label(&disabled, yesterday, 10);
        assert!(prompt.contains("выключены в /settings"));
        assert!(!prompt.contains("21:55"));

        let (prompt, label) = summary_gate_prompt_and_label(&ctx_at(12, 0), date(2026, 12, 30), 10);
        assert_eq!(label, "📖 Показать за 30.12");
        assert!(prompt.contains("За вчера сохраненной сводки нет."));
        assert!(prompt.ends_with("Показать последний выпуск за 30.12.2026?"));

        let mut older_disabled = ctx_at(12, 0);
        older_disabled.enabled = false;
        let (prompt, _) = summary_gate_prompt_and_label(&older_disabled, date(2026, 12, 30), 10);
        assert!(!prompt.contains("За вчера сохраненной сводки нет"));
        assert!(prompt.ends_with("Показать последний выпуск за 30.12.2026?"));

        let (prompt, label) = summary_gate_prompt_and_label(&ctx_at(12, 0), date(2027, 1, 3), 10);
        assert_eq!(label, "📖 Показать за 03.01");
        assert!(prompt.ends_with("Показать сохраненный выпуск за 03.01.2027?"));
    }

    #[test]
    fn summary_static_header_never_contains_countdown() {
        let cases = [
            (date(2027, 1, 2), "Сводка за сегодня (02.01.2027)"),
            (date(2027, 1, 1), "Сводка за вчера (01.01.2027)"),
            (date(2026, 12, 30), "Сводка за 30.12.2026"),
        ];
        for enabled in [true, false] {
            let mut ctx = ctx_at(19, 40);
            ctx.enabled = enabled;
            for (saved_date, expected) in cases {
                let header = summary_static_header(&ctx, saved_date);
                assert!(
                    header.contains(expected)
                        || (!enabled
                            && saved_date == date(2026, 12, 30)
                            && header.contains("Последняя сводка за 30.12.2026")),
                    "{header}"
                );
                assert!(!header.contains("через "), "{header}");
                assert!(!header.contains(" мин"), "{header}");
                assert!(!header.contains("21:55"), "{header}");
                assert_eq!(header.contains("выключено в /settings"), !enabled);
                assert!(header.ends_with("</i>\n\n"));
            }
        }
    }
}
