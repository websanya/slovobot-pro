#[allow(unused_imports)]
use super::*;

pub(super) async fn handle_privacy_command(
    bot: &AppBot,
    state: &AppState,
    msg: &Message,
    args: &str,
) -> AppResult<()> {
    let chat_id = msg.chat.id;
    let thread_id = msg.thread_id;
    if !is_group_chat(&msg.chat) {
        let retention = if state.cfg.storage.message_text_retention_days > 0 {
            format!(
                "Тексты сообщений автоматически очищаются через {} дн.",
                state.cfg.storage.message_text_retention_days
            )
        } else {
            "Автоочистка текстов по сроку не включена.".to_owned()
        };
        let gif_scope = if state.cfg.storage.is_global_gif_pool() {
            "общий для сервера (стикеры хранятся отдельно по чатам)"
        } else {
            "отдельно по чатам"
        };
        state.outbound.enqueue_html(
            bot,
            state,
            chat_id,
            None,
            Some(msg.id),
            format!(
                "🔒 <b>Приватность данных</b>\n\n\
                 Бот хранит счетчики активности, словарь, репутацию и (если включено в группе) архив текстов сообщений для цитат и пересчета статистики.\n\
                 • GIF-пул: <b>{gif_scope}</b>\n\
                 {retention}\n\n\
                 Выполните /forget_me в ЛС или в группе, чтобы удалить свои сохраненные тексты сообщений. Администраторы управляют режимом архива через /settings или /privacy."
            ),
        );
        return Ok(());
    }

    let trimmed = args.trim();
    if trimmed.is_empty() {
        if !acquire_command_cooldown(bot, state, msg, BotCommand::Privacy).await? {
            return Ok(());
        }
        let privacy = archive::get_chat_privacy(state.db.pool(), chat_id.0).await?;
        let archive_status = if privacy.archive_texts {
            "включен (сохраняются тексты для архива и цитат)"
        } else {
            "выключен (только статистика, тексты сообщений не сохраняются)"
        };
        let leave_status = if privacy.delete_archive_on_leave {
            "включено (тексты очищаются при удалении бота из чата)"
        } else {
            "выключено"
        };
        let retention = if state.cfg.storage.message_text_retention_days > 0 {
            format!("{} дн.", state.cfg.storage.message_text_retention_days)
        } else {
            "бессрочно".to_owned()
        };
        let gif_scope = if state.cfg.storage.is_global_gif_pool() {
            "общий для сервера (стикеры хранятся отдельно по чатам)"
        } else {
            "отдельно по чатам"
        };
        state.outbound.enqueue_ephemeral_html(
            bot,
            state,
            chat_id,
            thread_id,
            Some(msg.id),
            format!(
                "🔒 <b>Приватность этого чата</b>\n\n\
                 • Архив текстов: <b>{archive_status}</b>\n\
                 • Очистка при выходе бота: <b>{leave_status}</b>\n\
                 • Хранение текстов: <b>{retention}</b>\n\
                 • GIF-пул: <b>{gif_scope}</b>\n\n\
                 <b>Команды для участников:</b>\n\
                 <code>/forget_me</code> удалить свои сохраненные тексты в этом чате\n\n\
                 <b>Команды для администраторов:</b>\n\
                 <code>/privacy archive on|off</code> включить или выключить сохранение текстов\n\
                 <code>/privacy delete_on_leave on|off</code> автоочистка архива при выходе бота\n\
                 <code>/privacy purge confirm</code> очистить все сохраненные тексты в этом чате"
            ),
        );
        return Ok(());
    }

    if !is_message_from_chat_admin_cached(bot, state, msg).await {
        state.outbound.enqueue_ephemeral_html(
            bot,
            state,
            chat_id,
            thread_id,
            Some(msg.id),
            "Менять настройки приватности могут только администраторы чата.",
        );
        return Ok(());
    }

    let tokens: Vec<String> = trimmed
        .split_whitespace()
        .map(|t| t.to_lowercase())
        .collect();
    let parse_toggle = |v: &str| match v {
        "on" | "1" | "true" | "вкл" | "да" => Some(true),
        "off" | "0" | "false" | "выкл" | "нет" => Some(false),
        _ => None,
    };

    match tokens.as_slice() {
        [sub, val] if matches!(sub.as_str(), "archive" | "архив") => {
            if let Some(enabled) = parse_toggle(val) {
                archive::set_chat_archive_texts(state.db.pool(), chat_id.0, enabled).await?;
                state.archive_texts.insert(chat_id.0, enabled);
                let reply = if enabled {
                    "✅ Сохранение текстов сообщений в архиве включено."
                } else {
                    "✅ Режим только статистики включен: новые тексты сообщений больше не сохраняются в архив (счетчики слов, репутация и вызов «Без мата» продолжают работать)."
                };
                state.outbound.enqueue_ephemeral_html(
                    bot,
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    reply,
                );
                return Ok(());
            }
        }
        [sub, val] if matches!(sub.as_str(), "delete_on_leave" | "leave_delete") => {
            if let Some(enabled) = parse_toggle(val) {
                archive::set_chat_delete_archive_on_leave(state.db.pool(), chat_id.0, enabled)
                    .await?;
                let reply = if enabled {
                    "✅ Автоочистка архива текстов при удалении бота из чата включена."
                } else {
                    "✅ Автоочистка архива текстов при удалении бота из чата выключена."
                };
                state.outbound.enqueue_ephemeral_html(
                    bot,
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    reply,
                );
                return Ok(());
            }
        }
        [sub, confirm]
            if matches!(sub.as_str(), "purge" | "purge_archive")
                && matches!(confirm.as_str(), "confirm" | "подтвердить") =>
        {
            let cleared = archive::redact_chat_texts(state.db.pool(), chat_id.0).await?;
            state.outbound.enqueue_html(
                bot,
                state,
                chat_id,
                thread_id,
                Some(msg.id),
                format!(
                    "✅ Архив текстов этого чата очищен (обезличено сообщений: <b>{cleared}</b>). Счетчики статистики и репутация сохранены."
                ),
            );
            return Ok(());
        }
        _ => {}
    }

    state.outbound.enqueue_ephemeral_html(
        bot,
        state,
        chat_id,
        thread_id,
        Some(msg.id),
        "Использование:\n\
         <code>/privacy</code> показать текущие настройки\n\
         <code>/privacy archive on|off</code> включить или выключить сохранение текстов\n\
         <code>/privacy delete_on_leave on|off</code> очистка текстов при выходе бота\n\
         <code>/privacy purge confirm</code> очистить сохраненные тексты в чате",
    );
    Ok(())
}

pub(super) async fn handle_forget_me_command(
    bot: &AppBot,
    state: &AppState,
    msg: &Message,
) -> AppResult<()> {
    let chat_id = msg.chat.id;
    let thread_id = msg.thread_id;
    let Some(user) = msg.from.as_ref() else {
        return Ok(());
    };
    if !is_group_chat(&msg.chat) {
        return dm_settings::handle_dm_forget_me_entry(bot, state, msg).await;
    }
    if !acquire_command_cooldown(bot, state, msg, BotCommand::ForgetMe).await? {
        return Ok(());
    }
    // Двухшаговое подтверждение: удаление только по кнопке `fgm:do:<uid>` от автора команды.
    let uid = user.id.0;
    let label = user_display_name(user).replace('@', "＠");
    let text = format!(
        "🔒 <b>Удаление сохраненных текстов</b>\n\n\
         <b>{label}</b>, подтвердите удаление: стираются прошлые сохраненные тексты ваших сообщений \
         и дневные сводки в этом чате.\n\n\
         Числовые счетчики статистики, счетчики слов и уже созданные стикеры-цитаты остаются. \
         Новые сообщения продолжат сохраняться, пока в чате включена архивация текстов.",
        label = escape_html(&label)
    );
    let markup = teloxide::types::InlineKeyboardMarkup::new(vec![
        vec![teloxide::types::InlineKeyboardButton::callback(
            "✅ Удалить мои тексты",
            format!("fgm:do:{uid}"),
        )],
        vec![teloxide::types::InlineKeyboardButton::callback(
            "❌ Отмена",
            format!("fgm:cancel:{uid}"),
        )],
    ]);
    use teloxide::payloads::SendMessageSetters as _;
    let mut req = bot
        .send_message(chat_id, text)
        .parse_mode(teloxide::types::ParseMode::Html)
        .reply_markup(markup)
        .reply_parameters(teloxide::types::ReplyParameters::new(msg.id));
    if let Some(tid) = thread_id {
        req = req.message_thread_id(tid);
    }
    let sent = req
        .await
        .inspect_err(|err| state.metrics.record_telegram_error(err))?;
    crate::bot::telegram::schedule_linked_message_cleanup(
        bot,
        state,
        chat_id,
        sent.id,
        std::time::Duration::from_secs(90),
        Some(msg.id),
        None,
    )
    .await?;
    Ok(())
}

/// Разбирает callback `fgm:<do|cancel>:<owner_uid>` из группового `/forget_me`.
fn parse_group_forget_me_callback(data: &str) -> Option<(&str, u64)> {
    let rest = data.strip_prefix("fgm:")?;
    let (action, uid) = rest.split_once(':')?;
    let owner_uid = uid.parse().ok()?;
    match action {
        "do" | "cancel" => Some((action, owner_uid)),
        _ => None,
    }
}

/// Обрабатывает кнопки подтверждения группового `/forget_me` (`fgm:*`).
pub(in crate::bot::handlers) async fn handle_group_forget_me_callback(
    bot: &AppBot,
    state: &AppState,
    q: &teloxide::types::CallbackQuery,
) -> AppResult<()> {
    use teloxide::payloads::AnswerCallbackQuerySetters as _;
    let Some(data) = q.data.as_deref() else {
        return Ok(());
    };
    let Some((action, owner_uid)) = parse_group_forget_me_callback(data) else {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Запрос устарел, отправьте /forget_me заново.")
            .await;
        return Ok(());
    };
    let Some(msg) = q.regular_message() else {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Запрос устарел, отправьте /forget_me заново.")
            .await;
        return Ok(());
    };
    if !is_group_chat(&msg.chat) {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Запрос устарел, отправьте /forget_me заново.")
            .await;
        return Ok(());
    }
    if q.from.id.0 != owner_uid {
        bot.answer_callback_query(q.id.clone())
            .text("Подтвердить или отменить удаление может только автор команды.")
            .show_alert(true)
            .await?;
        return Ok(());
    }
    use teloxide::payloads::EditMessageTextSetters as _;
    if action == "cancel" {
        bot.edit_message_text(
            msg.chat.id,
            msg.id,
            "Удаление сохраненных текстов отменено.",
        )
        .reply_markup(teloxide::types::InlineKeyboardMarkup::default())
        .await?;
        let _ = bot.answer_callback_query(q.id.clone()).await;
        return Ok(());
    }
    if let Err(err) =
        archive::redact_user_texts_in_chat(state.db.pool(), msg.chat.id.0, owner_uid as i64).await
    {
        tracing::warn!(
            chat_id = msg.chat.id.0,
            user_id = owner_uid,
            error = %err,
            "group forget_me redaction failed"
        );
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Не удалось удалить тексты, попробуйте еще раз.")
            .show_alert(true)
            .await;
        return Ok(());
    }
    state.clear_achievement_dirty(Some(msg.chat.id.0), owner_uid as i64);
    let name = user_display_name(&q.from).replace('@', "＠");
    let text = format!(
        "✅ Готово, <b>{name}</b>: прошлые сохраненные тексты в этом чате удалены. \
         Числовые счетчики статистики, счетчики слов и созданные стикеры-цитаты сохранены; новые сообщения \
         продолжат сохраняться, пока включена архивация текстов.",
        name = escape_html(&name)
    );
    let _ = bot
        .edit_message_text(msg.chat.id, msg.id, text)
        .parse_mode(teloxide::types::ParseMode::Html)
        .reply_markup(teloxide::types::InlineKeyboardMarkup::default())
        .await
        .inspect_err(|err| {
            tracing::warn!(chat_id = msg.chat.id.0, error = %err, "group forget_me edit failed");
        });
    let _ = bot.answer_callback_query(q.id.clone()).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parse_group_forget_me_callback;

    #[test]
    fn parse_group_forget_me_callback_accepts_do_and_cancel() {
        assert_eq!(
            parse_group_forget_me_callback("fgm:do:42"),
            Some(("do", 42))
        );
        assert_eq!(
            parse_group_forget_me_callback("fgm:cancel:42"),
            Some(("cancel", 42))
        );
    }

    #[test]
    fn parse_group_forget_me_callback_rejects_invalid() {
        assert_eq!(parse_group_forget_me_callback("fgm:"), None);
        assert_eq!(parse_group_forget_me_callback("fgm:do:"), None);
        assert_eq!(parse_group_forget_me_callback("fgm:maybe:42"), None);
        assert_eq!(parse_group_forget_me_callback("fgm:do:abc"), None);
        assert_eq!(parse_group_forget_me_callback("fgm:do:42:extra"), None);
        assert_eq!(parse_group_forget_me_callback("fm:do:42"), None);
    }
}
