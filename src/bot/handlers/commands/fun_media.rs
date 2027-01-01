#[allow(unused_imports)]
use super::*;

#[cfg(feature = "fun")]
pub(super) const AI_NOT_CONFIGURED_REPLY: &str =
    "ИИ-анекдоты еще не настроены. Пока можно попробовать /anek.";
#[cfg(feature = "fun")]
pub(super) const AI_UPSTREAM_ERROR_REPLIES: &[&str] = &[
    "ИИ решил устроить глобальный шатдаун, лишь бы не придумывать этот анекдот.",
    "Нейросеть увидела запрос и выдернула вилку из розетки. Попробуйте позже.",
    "ИИ притворился, что его нет дома. Постучите еще раз попозже.",
    "Нейросеть ушла на перекур вместо того, чтобы шутить. Попробуйте чуть позже.",
    "Нейросеть предпочла упасть, но не рассказывать этот анекдот. Попробуйте еще раз.",
];

#[cfg(feature = "fun")]
pub(super) fn anek_more_keyboard() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::callback(
        "🎲 Еще",
        "md:a:r",
    )]])
}

#[cfg(feature = "fun")]
pub(super) fn parse_gif_args(args: &str) -> (bool, i64) {
    let mut approved_only = true;
    let mut count = 1i64;
    for tok in args.split_whitespace() {
        let lower = tok.to_ascii_lowercase();
        if matches!(lower.as_str(), "new" | "vote" | "новые") {
            approved_only = false;
        } else if let Ok(n) = lower.parse::<i64>() {
            count = n.clamp(1, 12);
        }
    }
    (approved_only, count)
}

#[cfg(feature = "fun")]
pub(super) fn parse_sticker_args(args: &str) -> (bool, i64) {
    let mut frequent = false;
    let mut count = 1i64;
    for tok in args.split_whitespace() {
        let lower = tok.to_ascii_lowercase();
        if matches!(lower.as_str(), "top" | "freq" | "частые") {
            frequent = true;
        } else if let Ok(n) = lower.parse::<i64>() {
            count = n.clamp(1, 12);
        }
    }
    (frequent, count)
}

#[cfg(feature = "fun")]
pub(super) async fn dispatch_gif_fetch(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    thread_id: Option<teloxide::types::ThreadId>,
    reply_to: Option<teloxide::types::MessageId>,
    approved_only: bool,
    count: i64,
) -> AppResult<()> {
    let pool_scope = (!state.cfg.storage.is_global_gif_pool()).then_some(chat_id.0);
    let items = media_pool::fetch_gifs(state.db.pool(), pool_scope, approved_only, count).await?;
    if items.is_empty() {
        let (empty_msg, btn_label, btn_cb) = if approved_only {
            (
                "Одобренных гифок пока нет. Нажмите «Новые», чтобы оценить гифки из очереди, или отправьте пару GIF в чат.",
                "🗳 Новые на оценку",
                "md:g:n",
            )
        } else {
            (
                "Новых гифок на оценку пока нет: все уже оценены или пул пуст. Отправьте любую GIF в чат, чтобы пополнить очередь.",
                "🎲 Показать одобренные",
                "md:g:a",
            )
        };
        state.outbound.enqueue_ephemeral_markup_html(
            bot,
            state,
            chat_id,
            thread_id,
            reply_to,
            empty_msg,
            InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::callback(
                btn_label, btn_cb,
            )]]),
        );
        return Ok(());
    }
    let batch = items.into_iter().map(|i| (i.id, i.file_id)).collect();
    state
        .outbound
        .enqueue_media_batch(bot, state, chat_id, thread_id, reply_to, true, batch);
    Ok(())
}

#[cfg(feature = "fun")]
pub(super) async fn dispatch_sticker_fetch(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    thread_id: Option<teloxide::types::ThreadId>,
    reply_to: Option<teloxide::types::MessageId>,
    frequent: bool,
    count: i64,
) -> AppResult<()> {
    let pool_scope = (!state.cfg.storage.is_global_sticker_pool()).then_some(chat_id.0);
    let items = media_pool::fetch_stickers(state.db.pool(), pool_scope, frequent, count).await?;
    if items.is_empty() {
        if frequent {
            state.outbound.enqueue_ephemeral_markup_html(
                bot,
                state,
                chat_id,
                thread_id,
                reply_to,
                "Частых стикеров в этом чате пока не накопилось. Отправляйте любимые стикеры в чат или нажмите «Случайный».",
                InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::callback(
                    "🎲 Случайный стикер",
                    "md:s:r",
                )]]),
            );
        } else {
            state.outbound.enqueue_ephemeral_html(
                bot,
                state,
                chat_id,
                thread_id,
                reply_to,
                "Стикеров в пуле этого чата пока нет. Отправляйте стикеры в чат, чтобы пополнить пул.",
            );
        }
        return Ok(());
    }
    let batch = items.into_iter().map(|i| (i.id, i.file_id)).collect();
    state
        .outbound
        .enqueue_media_batch(bot, state, chat_id, thread_id, reply_to, false, batch);
    Ok(())
}

/// Subcommand of the inline media admin flow.
#[cfg(feature = "fun")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum InlineMediaSubcmd {
    Publish { tags: Option<String> },
    Unpublish { file_unique_id: Option<String> },
}

/// Parse "pub/publish [tags]" and "unpub/unpublish [file_unique_id]" from the
/// first token, case-insensitively.
#[cfg(feature = "fun")]
pub(super) fn parse_inline_media_subcmd(args: &str) -> Option<InlineMediaSubcmd> {
    let trimmed = args.trim_start();
    let (first, rest) = match trimmed.split_once(char::is_whitespace) {
        Some((tok, tail)) => (tok, tail.trim()),
        None => (trimmed, ""),
    };
    if first.is_empty() {
        return None;
    }
    let lower = first.to_ascii_lowercase();
    match lower.as_str() {
        "pub" | "publish" => {
            let tags = if rest.is_empty() {
                None
            } else {
                Some(rest.to_owned())
            };
            Some(InlineMediaSubcmd::Publish { tags })
        }
        "unpub" | "unpublish" => {
            let file_unique_id = rest.split_whitespace().next().map(str::to_owned);
            Some(InlineMediaSubcmd::Unpublish { file_unique_id })
        }
        _ => None,
    }
}

/// Handle an inline publish/unpublish admin command. Returns `false` only when
/// this is a private chat from a non-owner user, so the caller can reply with
/// the legacy text instead.
#[cfg(feature = "fun")]
pub(in crate::bot::handlers) async fn handle_inline_media_admin_cmd(
    bot: &AppBot,
    state: &AppState,
    msg: &teloxide::types::Message,
    expected_kind: &str,
    subcmd: InlineMediaSubcmd,
) -> AppResult<bool> {
    let chat = &msg.chat;
    let is_group = is_group_chat(chat);
    let chat_id = chat.id;
    let thread_id = msg.thread_id;
    let user_id = msg.from.as_ref().map(|u| u.id.0 as i64);
    let reply = msg
        .reply_to_message()
        .filter(|r| !(msg.is_topic_message && Some(r.id.0) == msg.thread_id.map(|t| t.0.0)));

    if !is_group {
        let is_owner = state
            .cfg
            .telegram
            .owner_user_id
            .is_some_and(|owner| user_id == Some(owner));
        if !is_owner {
            return Ok(false);
        }
        let fuid = match (&subcmd, reply) {
            (
                InlineMediaSubcmd::Unpublish {
                    file_unique_id: Some(fuid),
                },
                _,
            ) => fuid.clone(),
            (_, Some(reply)) => {
                // source_chat_id = 0 is a sentinel: the owner's private chat id must not
                // be stored as the media source. inline_approved_by still records user_id.
                apply_inline_publish(bot, state, msg, reply, expected_kind, &subcmd, 0).await?;
                return Ok(true);
            }
            (_, None) => {
                let hint = if expected_kind == "sticker" {
                    "Ответьте на стикер командой <code>/sticker pub [теги]</code> или <code>/sticker unpub</code>. Отозвать публикацию без ответа можно командой <code>/sticker unpub &lt;file_unique_id&gt;</code>."
                } else {
                    "Ответьте на GIF командой <code>/gif pub [теги]</code> или <code>/gif unpub</code>. Отозвать публикацию без ответа можно командой <code>/gif unpub &lt;file_unique_id&gt;</code>."
                };
                state.outbound.enqueue_ephemeral_html(
                    bot,
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    hint,
                );
                return Ok(true);
            }
        };
        let outcome = media_pool::set_media_inline_public(
            state.db.pool(),
            media_pool::InlinePublishTarget::ByFileUniqueId {
                file_unique_id: fuid,
            },
            expected_kind,
            false,
            None,
            user_id,
        )
        .await?;
        let text = match outcome {
            media_pool::InlinePublishOutcome::Updated { .. } => {
                state.inline_state.invalidate_public_cache();
                "Разрешение на внешнюю inline-выдачу отозвано."
            }
            media_pool::InlinePublishOutcome::NotFound => "Медиа с таким ID не найдено в пуле.",
            media_pool::InlinePublishOutcome::WrongKind => {
                "Указанный файл относится к другому типу медиа."
            }
            media_pool::InlinePublishOutcome::BlockedGoldPool
            | media_pool::InlinePublishOutcome::BlockedBanned => {
                "Это медиа не участвует во внешней inline-выдаче."
            }
        };
        state
            .outbound
            .enqueue_ephemeral_html(bot, state, chat_id, thread_id, Some(msg.id), text);
        return Ok(true);
    }

    // Group chat: fresh uncached admin check (fail-closed).
    if !crate::bot::telegram::is_message_from_chat_admin(bot, &state.metrics, msg).await {
        state.outbound.enqueue_ephemeral_html(
            bot,
            state,
            chat_id,
            thread_id,
            Some(msg.id),
            "Только для администраторов чата.",
        );
        return Ok(true);
    }

    // Trust gate: global inline publication is allowed only for the bot owner
    // or admins of trusted groups/supergroups. Empty allowlist = fail-closed.
    let is_bot_owner = state
        .cfg
        .telegram
        .owner_user_id
        .is_some_and(|owner| user_id == Some(owner));
    let is_trusted_chat = if is_bot_owner {
        true
    } else {
        let allowlist = &state.cfg.telegram.inline_publish_chat_ids;
        if allowlist.contains(&chat_id.0) {
            true
        } else if !allowlist.is_empty() {
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM chat_migrations WHERE new_chat_id = $1 AND old_chat_id = ANY($2))",
            )
            .bind(chat_id.0)
            .bind(allowlist.as_slice())
            .fetch_one(state.db.pool())
            .await?
        } else {
            false
        }
    };
    if !is_bot_owner && !is_trusted_chat {
        state.outbound.enqueue_ephemeral_html(
            bot,
            state,
            chat_id,
            thread_id,
            Some(msg.id),
            "Публикация медиа в общий inline-каталог бота разрешена только в доверенных чатах (список <code>inline_publish_chat_ids</code> задает владелец бота).",
        );
        return Ok(true);
    }

    let Some(reply) = reply else {
        let hint = if expected_kind == "sticker" {
            "Ответьте этой командой на стикер (или на стикер от бота)."
        } else {
            "Ответьте этой командой на GIF (или на GIF от бота)."
        };
        state
            .outbound
            .enqueue_ephemeral_html(bot, state, chat_id, thread_id, Some(msg.id), hint);
        return Ok(true);
    };

    apply_inline_publish(bot, state, msg, reply, expected_kind, &subcmd, chat_id.0).await?;
    Ok(true)
}

/// Resolve the replied-to message into a publish target. `direct_chat_id` becomes
/// `source_chat_id` for media taken directly from the message (0 for owner DMs).
#[cfg(feature = "fun")]
fn build_inline_publish_target(
    state: &AppState,
    reply: &teloxide::types::Message,
    expected_kind: &str,
    direct_chat_id: i64,
    publishing: bool,
) -> media_pool::InlinePublishTarget {
    let is_this_bot =
        |u: &teloxide::types::User| i64::try_from(u.id.0).ok() == Some(state.bot_user_id);
    let forwarded_from_bot = matches!(
        reply.forward_origin(),
        Some(teloxide::types::MessageOrigin::User { sender_user, .. }) if is_this_bot(sender_user)
    );
    // Forwards and inline results carry the bot's media under a human sender. Publishing
    // them stays fail-closed; revoking resolves directly by file_unique_id.
    let replied_is_bot = reply.from.as_ref().is_some_and(is_this_bot)
        || (publishing && (reply.via_bot.as_ref().is_some_and(is_this_bot) || forwarded_from_bot));

    if replied_is_bot {
        // Never allow Direct publishing of bot-authored stickers (e.g. /q renders that may
        // later live in private Gold Pool packs); require an explicit bot_sent_media row.
        media_pool::InlinePublishTarget::SentMessage {
            chat_id: reply.chat.id.0,
            message_id: reply.id.0,
        }
    } else if expected_kind == "gif" {
        if let Some(anim) = reply.animation() {
            let media_format = if anim
                .mime_type
                .as_ref()
                .is_some_and(|m| m.as_ref().eq_ignore_ascii_case("image/gif"))
            {
                "gif"
            } else {
                "mpeg4_gif"
            };
            media_pool::InlinePublishTarget::Direct {
                chat_id: direct_chat_id,
                pool_kind: "gif".to_owned(),
                file_unique_id: anim.file.unique_id.0.clone(),
                file_id: anim.file.id.0.clone(),
                media_format: Some(media_format.to_owned()),
                emoji: None,
                sticker_set_name: None,
            }
        } else {
            media_pool::InlinePublishTarget::SentMessage {
                chat_id: reply.chat.id.0,
                message_id: reply.id.0,
            }
        }
    } else if let Some(st) = reply.sticker() {
        let media_format = if st.is_animated() {
            "sticker_animated"
        } else if st.is_video() {
            "sticker_video"
        } else {
            "sticker_static"
        };
        media_pool::InlinePublishTarget::Direct {
            chat_id: direct_chat_id,
            pool_kind: "sticker".to_owned(),
            file_unique_id: st.file.unique_id.0.clone(),
            file_id: st.file.id.0.clone(),
            media_format: Some(media_format.to_owned()),
            emoji: st.emoji.clone(),
            sticker_set_name: st.set_name.clone(),
        }
    } else {
        media_pool::InlinePublishTarget::SentMessage {
            chat_id: reply.chat.id.0,
            message_id: reply.id.0,
        }
    }
}

/// Publish or unpublish the replied-to media and report the outcome. Callers must
/// have already authorized the user.
#[cfg(feature = "fun")]
async fn apply_inline_publish(
    bot: &AppBot,
    state: &AppState,
    msg: &teloxide::types::Message,
    reply: &teloxide::types::Message,
    expected_kind: &str,
    subcmd: &InlineMediaSubcmd,
    direct_chat_id: i64,
) -> AppResult<()> {
    let user_id = msg.from.as_ref().map(|u| u.id.0 as i64);
    let (inline_public, tags) = match subcmd {
        InlineMediaSubcmd::Publish { tags } => (true, tags.as_deref()),
        InlineMediaSubcmd::Unpublish { .. } => (false, None),
    };
    let target =
        build_inline_publish_target(state, reply, expected_kind, direct_chat_id, inline_public);

    let outcome = media_pool::set_media_inline_public(
        state.db.pool(),
        target,
        expected_kind,
        inline_public,
        tags,
        user_id,
    )
    .await?;

    if matches!(outcome, media_pool::InlinePublishOutcome::Updated { .. }) {
        state.inline_state.invalidate_public_cache();
    }
    state.outbound.enqueue_ephemeral_html(
        bot,
        state,
        msg.chat.id,
        msg.thread_id,
        Some(msg.id),
        inline_publish_reply_text(expected_kind, outcome),
    );
    Ok(())
}

/// User-facing text for the outcome of a reply-based publish/unpublish.
#[cfg(feature = "fun")]
fn inline_publish_reply_text(
    expected_kind: &str,
    outcome: media_pool::InlinePublishOutcome,
) -> String {
    let kind_label = if expected_kind == "sticker" {
        "Стикер"
    } else {
        "GIF"
    };
    match outcome {
        media_pool::InlinePublishOutcome::Updated {
            file_unique_id,
            inline_public,
            tags,
        } => {
            if inline_public {
                if let Some(t) = tags.as_deref() {
                    format!(
                        "{kind_label} разрешен для внешней inline-выдачи. Теги: <code>{}</code>. ID для отзыва: <code>{}</code>.",
                        escape_html(t),
                        escape_html(&file_unique_id)
                    )
                } else {
                    format!(
                        "{kind_label} разрешен для внешней inline-выдачи. ID для отзыва: <code>{}</code>.",
                        escape_html(&file_unique_id)
                    )
                }
            } else {
                "Разрешение на внешнюю inline-выдачу отозвано.".to_owned()
            }
        }
        media_pool::InlinePublishOutcome::BlockedGoldPool => {
            "Стикер из стикерпака чата нельзя публиковать в глобальный inline.".to_owned()
        }
        media_pool::InlinePublishOutcome::BlockedBanned => {
            "Это медиа скрыто модерацией и не может быть опубликовано.".to_owned()
        }
        media_pool::InlinePublishOutcome::NotFound => {
            "Не удалось найти медиа в пуле по этому сообщению.".to_owned()
        }
        media_pool::InlinePublishOutcome::WrongKind => {
            "В ответе указан другой тип медиа.".to_owned()
        }
    }
}

#[cfg(feature = "fun")]
pub(in crate::bot::handlers) async fn handle_media_callback(
    bot: &AppBot,
    state: &AppState,
    q: &CallbackQuery,
) -> AppResult<()> {
    let data = q.data.as_deref().unwrap_or("");
    let Some(msg) = q.regular_message() else {
        bot.answer_callback_query(q.id.clone()).await?;
        return Ok(());
    };
    let chat_id = msg.chat.id;
    let thread_id = msg.thread_id;
    let is_group = is_group_chat(&msg.chat);

    if is_group
        && !state
            .chat_settings()
            .chat_modules(chat_id.0)
            .await?
            .is_enabled(modules::FeatureModule::Fun)
    {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Модуль «Анекдоты и мемы» отключен в этом чате.")
            .show_alert(true)
            .await;
        return Ok(());
    }

    match data {
        "md:v:1" | "md:v:-1" => {
            if !is_group {
                let _ = bot.answer_callback_query(q.id.clone()).await;
                return Ok(());
            }
            let vote = if data == "md:v:1" { 1i16 } else { -1i16 };
            if let Some(outcome) = media_pool::vote_on_sent_media(
                state.db.pool(),
                chat_id.0,
                msg.id.0,
                q.from.id.0 as i64,
                vote,
                state.cfg.storage.gif_approval_score,
            )
            .await?
            {
                if outcome.new_status == "banned" {
                    state.inline_state.invalidate_public_cache();
                }
                if vote > 0 {
                    state.gif_cleanup.keep(chat_id, msg.id);
                }
                let label = match outcome.new_status.as_str() {
                    "approved" => "Одобрена",
                    "banned" => "Скрыта",
                    _ => "На голосовании",
                };
                let _ = bot
                    .answer_callback_query(q.id.clone())
                    .text(format!("Гифка: {label} (рейтинг: {})", outcome.score))
                    .await;
            } else {
                let _ = bot
                    .answer_callback_query(q.id.clone())
                    .text("Эта гифка уже не в очереди голосования.")
                    .await;
            }
            return Ok(());
        }
        "md:g:a" | "md:g:n" => {
            if !is_group {
                let _ = bot.answer_callback_query(q.id.clone()).await;
                return Ok(());
            }
            if !get_cached_gif_enabled(state, chat_id.0).await? {
                let _ = bot
                    .answer_callback_query(q.id.clone())
                    .text("Гифки отключены в этом чате.")
                    .show_alert(true)
                    .await;
                return Ok(());
            }
            let uid = q.from.id.0 as i64;
            let chat_cd = get_cached_chat_cooldowns(state, chat_id.0).await?;
            if let Err(rej) = state.command_cooldowns.check_and_record(
                &state.cfg.cooldowns,
                Some(&chat_cd),
                chat_id.0,
                uid,
                BotCommand::Gif,
            ) {
                let secs = match rej.hit {
                    CooldownHit::User { remaining_secs }
                    | CooldownHit::Global { remaining_secs } => remaining_secs,
                };
                let _ = bot
                    .answer_callback_query(q.id.clone())
                    .text(format!("Подождите {secs} сек."))
                    .await;
                return Ok(());
            }
            let _ = bot.answer_callback_query(q.id.clone()).await;
            let approved_only = data == "md:g:a";
            let bot_c = bot.clone();
            let state_c = state.clone();
            state.command_tasks.spawn(async move {
                let _ = dispatch_gif_fetch(
                    &bot_c,
                    &state_c,
                    chat_id,
                    thread_id,
                    None,
                    approved_only,
                    1,
                )
                .await;
            });
            return Ok(());
        }
        "md:s:r" | "md:s:f" => {
            if !is_group {
                let _ = bot.answer_callback_query(q.id.clone()).await;
                return Ok(());
            }
            let uid = q.from.id.0 as i64;
            let chat_cd = get_cached_chat_cooldowns(state, chat_id.0).await?;
            if let Err(rej) = state.command_cooldowns.check_and_record(
                &state.cfg.cooldowns,
                Some(&chat_cd),
                chat_id.0,
                uid,
                BotCommand::Sticker,
            ) {
                let secs = match rej.hit {
                    CooldownHit::User { remaining_secs }
                    | CooldownHit::Global { remaining_secs } => remaining_secs,
                };
                let _ = bot
                    .answer_callback_query(q.id.clone())
                    .text(format!("Подождите {secs} сек."))
                    .await;
                return Ok(());
            }
            let _ = bot.answer_callback_query(q.id.clone()).await;
            let frequent = data == "md:s:f";
            let bot_c = bot.clone();
            let state_c = state.clone();
            state.command_tasks.spawn(async move {
                let _ =
                    dispatch_sticker_fetch(&bot_c, &state_c, chat_id, thread_id, None, frequent, 1)
                        .await;
            });
            return Ok(());
        }
        "md:a:r" => {
            let uid = q.from.id.0 as i64;
            let chat_cd = if is_group {
                Some(get_cached_chat_cooldowns(state, chat_id.0).await?)
            } else {
                None
            };
            if let Err(rej) = state.command_cooldowns.check_and_record(
                &state.cfg.cooldowns,
                chat_cd.as_deref(),
                chat_id.0,
                uid,
                BotCommand::Anek,
            ) {
                let secs = match rej.hit {
                    CooldownHit::User { remaining_secs }
                    | CooldownHit::Global { remaining_secs } => remaining_secs,
                };
                let _ = bot
                    .answer_callback_query(q.id.clone())
                    .text(format!("Подождите {secs} сек."))
                    .await;
                return Ok(());
            }
            let _ = bot.answer_callback_query(q.id.clone()).await;
            let bot_c = bot.clone();
            let state_c = state.clone();
            state.command_tasks.spawn(async move {
                let result = jokes::get_anekdot(
                    state_c.db.pool(),
                    &state_c.http,
                    &state_c.metrics,
                    &state_c.tasks,
                    &state_c.anek_searches,
                    &state_c.anekdot_base_url,
                    AnekRequest::Category(jokes::AnekCategory::Random),
                )
                .await;
                match result {
                    Ok(Some(joke)) => {
                        state_c.outbound.enqueue_collapsible_markup_html(
                            &bot_c,
                            &state_c,
                            chat_id,
                            thread_id,
                            None,
                            jokes::format_anekdot_html(&joke),
                            anek_more_keyboard(),
                            Some("Анекдот:"),
                            collapse_thresholds(&state_c),
                        );
                    }
                    _ => {
                        state_c.outbound.enqueue_ephemeral_markup_html(
                            &bot_c,
                            &state_c,
                            chat_id,
                            thread_id,
                            None,
                            "Не удалось загрузить анекдот. Попробуйте чуть позже.",
                            InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::callback(
                                "🔄 Повторить",
                                "md:a:r",
                            )]]),
                        );
                    }
                }
            });
            return Ok(());
        }
        _ => {}
    }
    let _ = bot.answer_callback_query(q.id.clone()).await;
    Ok(())
}
