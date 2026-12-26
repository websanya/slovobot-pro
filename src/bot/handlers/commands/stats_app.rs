#[allow(unused_imports)]
use super::*;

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

    let enabled: bool = sqlx::query_scalar(
        "SELECT COALESCE(daily_summary_enabled, TRUE) FROM chats WHERE chat_id = $1",
    )
    .bind(chat_id.0)
    .fetch_optional(state.db.pool())
    .await?
    .unwrap_or(true);

    let saved =
        crate::features::ai_summary::load_latest_daily_summary(state.db.pool(), chat_id.0).await?;
    let Some(saved) = saved else {
        let reply = if enabled {
            "Сохраненных саммари для этого чата пока нет. Первое выйдет в 21:55, если за день наберется от 5 сообщений."
        } else {
            "Вечерние саммари выключены в /settings, а сохраненных выпусков пока нет."
        };
        if let Some(user) = msg.from.as_ref() {
            match crate::bot::telegram::send_user_only_html(
                bot, state, chat_id, thread_id, user.id.0, reply, None,
            )
            .await
            {
                Ok(Some(_)) => {
                    let _ = crate::bot::telegram::schedule_trigger_cleanup(
                        bot,
                        state,
                        chat_id,
                        None,
                        Some(msg.id),
                        Duration::from_secs(
                            crate::bot::telegram::TRIGGER_CLEANUP_DELAY_SECS as u64,
                        ),
                    )
                    .await;
                    return Ok(());
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(chat_id = chat_id.0, error = %err, "ephemeral /summary empty notice failed");
                    return Ok(());
                }
            }
        }
        state.outbound.enqueue_ephemeral_html(
            bot,
            state,
            chat_id,
            thread_id,
            Some(msg.id),
            reply.to_owned(),
        );
        return Ok(());
    };

    let date_label = saved.summary_date.format("%d.%m.%Y");
    let header = if enabled {
        format!("<i>Сохраненная сводка за {date_label}</i>\n\n")
    } else {
        format!("<i>Автосаммари выключено в /settings. Последняя сводка за {date_label}</i>\n\n")
    };
    let full_html = format!("{header}{}", saved.html);
    let chunks = crate::bot::telegram::split_telegram_html(
        &full_html,
        crate::bot::telegram::MAX_TELEGRAM_HTML_UTF16,
    );

    if let Some(user) = msg.from.as_ref() {
        let share_id = crate::bot::telegram::create_shareable_snapshot(
            state,
            chat_id,
            user.id.0,
            &user.first_name,
            &header,
            Some(&saved),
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
            if all_ok {
                let _ = crate::bot::telegram::schedule_trigger_cleanup(
                    bot,
                    state,
                    chat_id,
                    None,
                    Some(msg.id),
                    Duration::from_secs(crate::bot::telegram::TRIGGER_CLEANUP_DELAY_SECS as u64),
                )
                .await;
            }
            return Ok(());
        }
    }

    if let Err(err) = crate::bot::telegram::send_content_html(
        bot,
        state,
        chat_id,
        thread_id,
        Some(msg.id),
        &full_html,
    )
    .await
    {
        tracing::warn!(chat_id = chat_id.0, error = %err, "public /summary fallback send failed");
    }
    Ok(())
}
