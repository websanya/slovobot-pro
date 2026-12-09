use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use chrono::{DateTime, Utc};
use rand::RngExt;
use teloxide::payloads::{SendAnimationSetters, SendAudioSetters, SendStickerSetters};
use teloxide::prelude::*;
use teloxide::types::{
    ChatAction, ChatMemberKind, ChatMemberUpdated, InputFile, MessageEntityKind, ReplyParameters,
};
use tracing::{debug, info, warn};

use crate::bot::commands::{
    BotCommand, dm_commands_text, group_commands_text, parse_batch_count, parse_command,
};
use crate::bot::quote_handler::{
    enqueue_dm_forwarded_quote, extract_forward_json, handle_qpack_callback,
    handle_qsettings_callback, handle_qsettings_command, handle_qtop_callback,
    handle_quote_command, handle_quote_delete, handle_quote_pack_command, handle_quote_position,
    handle_quote_save, handle_sticker_top_command,
};
use crate::bot::telegram::{
    chat_type_str, extract_media_info, extract_profanity_skip_ranges, extract_quote_entities,
    extract_special_card, is_forum_chat, is_group_chat, is_message_from_chat_admin,
    is_thread_not_found, send_chat_action, send_html,
};
use crate::bot::{AppBot, AppState, ChatMeta, UserMeta};
use crate::db::archive::{self, EditedMessage, NewMessage};
use crate::db::media_pool;
use crate::db::nofuck::{self, ChallengeStartOutcome};
use crate::db::quotes;
use crate::db::rep::{self, ChatRepTriggers};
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
use crate::render::QuoteEntity;

pub async fn handle_message(bot: AppBot, msg: Message, state: AppState) -> ResponseResult<()> {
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

pub async fn handle_edited_message(
    bot: AppBot,
    msg: Message,
    state: AppState,
) -> ResponseResult<()> {
    state.metrics.updates_total.fetch_add(1, Ordering::Relaxed);
    if let Err(err) = process_edited_message(&bot, &msg, &state).await {
        warn!(error = %err, chat_id = msg.chat.id.0, msg_id = msg.id.0, "error handling message edit");
    }
    Ok(())
}

fn classify_bot_membership(kind: &ChatMemberKind) -> (&'static str, bool) {
    match kind {
        ChatMemberKind::Owner(_) | ChatMemberKind::Administrator(_) => ("administrator", true),
        ChatMemberKind::Member(_) => ("member", false),
        ChatMemberKind::Restricted(restricted) if restricted.is_member => ("restricted", false),
        ChatMemberKind::Restricted(_) | ChatMemberKind::Left => ("left", false),
        ChatMemberKind::Banned(_) => ("kicked", false),
    }
}

fn is_inactive_bot_status(status: &str) -> bool {
    matches!(status, "left" | "kicked")
}

fn invalidate_chat_caches(state: &AppState, chat_id: i64) {
    state.known_chats.invalidate(&chat_id);
    state.rep_triggers.invalidate(&chat_id);
    state.rating_enabled.invalidate(&chat_id);
    state.gif_enabled.invalidate(&chat_id);
    state.toxic_holders.invalidate(&chat_id);
    state.chat_ranks.invalidate(&chat_id);
}

fn chat_pack_lock(state: &AppState, chat_id: i64) -> Arc<tokio::sync::Mutex<()>> {
    state
        .pack_locks
        .entry(chat_id)
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

#[derive(Clone)]
pub struct PendingBotMembership {
    seq: u64,
    update: ChatMemberUpdated,
    reload_nofuck: bool,
}

async fn persist_bot_membership(state: &AppState, pending: &PendingBotMembership) -> AppResult<()> {
    let chat = &pending.update.chat;
    let chat_id = chat.id.0;
    let (old_status, _) = classify_bot_membership(&pending.update.old_chat_member.kind);
    let (new_status, bot_is_admin) = classify_bot_membership(&pending.update.new_chat_member.kind);
    if is_inactive_bot_status(new_status) {
        invalidate_chat_caches(state, chat_id);
        state.active_nofuck.retain(|(id, _)| *id != chat_id);
    }
    let pool = state.db.pool();
    let updated = archive::update_bot_chat_membership(
        pool,
        chat_id,
        chat_type_str(chat),
        chat.title(),
        chat.username(),
        is_forum_chat(chat),
        new_status,
        bot_is_admin,
    )
    .await?;

    state.known_chats.invalidate(&chat_id);
    if updated && pending.reload_nofuck {
        for pair in nofuck::load_active_participants_for_chat(pool, chat_id).await? {
            state.active_nofuck.insert(pair);
        }
    }
    state
        .pending_bot_memberships
        .remove_if(&chat_id, |_, entry| entry.seq == pending.seq);
    if updated {
        info!(
            chat_id,
            old_status, new_status, bot_is_admin, "bot chat membership updated"
        );
    }
    Ok(())
}

pub async fn handle_my_chat_member(
    _bot: AppBot,
    update: ChatMemberUpdated,
    state: AppState,
) -> ResponseResult<()> {
    let seq = state.metrics.updates_total.fetch_add(1, Ordering::Relaxed);
    let chat_id = update.chat.id.0;
    let member_user_id = update.new_chat_member.user.id.0 as i64;
    if member_user_id != state.bot_user_id {
        warn!(
            chat_id,
            member_user_id,
            bot_user_id = state.bot_user_id,
            "ignoring membership update for a different user"
        );
        return Ok(());
    }
    let (old_status, _) = classify_bot_membership(&update.old_chat_member.kind);
    let (new_status, _) = classify_bot_membership(&update.new_chat_member.kind);
    let inactive = is_inactive_bot_status(new_status);
    let reload_nofuck = !inactive
        && (is_inactive_bot_status(old_status)
            || state
                .pending_bot_memberships
                .get(&chat_id)
                .is_some_and(|pending| pending.reload_nofuck));
    let pending = PendingBotMembership {
        seq,
        update,
        reload_nofuck,
    };
    state.pending_bot_memberships.insert(chat_id, pending);
    for delay in [Some(1), Some(2), Some(4), Some(8), None] {
        match retry_bot_membership_with_lock(&state, chat_id, Some(seq)).await {
            Ok(()) => break,
            Err(err) => warn!(error = %err, chat_id, "error updating bot chat membership"),
        }
        let Some(delay) = delay.filter(|_| inactive) else {
            break;
        };
        tokio::select! {
            _ = state.shutdown.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_secs(delay)) => {}
        }
    }
    Ok(())
}

async fn membership_deadline(
    state: &AppState,
    attempt: impl std::future::Future<Output = AppResult<()>>,
) -> AppResult<()> {
    tokio::select! {
        _ = state.shutdown.cancelled() => Err(anyhow::anyhow!("membership update interrupted by shutdown").into()),
        result = tokio::time::timeout(Duration::from_secs(10), attempt) => result.map_err(anyhow::Error::from)?,
    }
}

async fn retry_bot_membership_with_lock(
    state: &AppState,
    chat_id: i64,
    seq: Option<u64>,
) -> AppResult<()> {
    membership_deadline(state, async {
        let lock = chat_pack_lock(state, chat_id);
        let _guard = lock.lock().await;
        retry_bot_membership(state, chat_id, seq).await
    })
    .await
}

// The caller holds the chat lock while reading and persisting the pending entry.
async fn retry_bot_membership(state: &AppState, chat_id: i64, seq: Option<u64>) -> AppResult<()> {
    let pending = state
        .pending_bot_memberships
        .get(&chat_id)
        .filter(|pending| seq.is_none_or(|seq| pending.seq == seq))
        .map(|pending| pending.value().clone());
    if let Some(pending) = pending {
        persist_bot_membership(state, &pending).await?;
    }
    Ok(())
}

pub async fn handle_callback_query(
    bot: AppBot,
    q: CallbackQuery,
    state: AppState,
) -> ResponseResult<()> {
    state.metrics.updates_total.fetch_add(1, Ordering::Relaxed);
    let data = q.data.as_deref().unwrap_or("");
    let res = if data.starts_with("qpack:") {
        handle_qpack_callback(&bot, &state, &q).await
    } else if data.starts_with("qtop:") {
        handle_qtop_callback(&bot, &state, &q).await
    } else {
        handle_qsettings_callback(&bot, &state, &q).await
    };
    if let Err(err) = res {
        warn!(error = %err, "error handling callback query");
    }
    Ok(())
}

fn spawn_heavy_command<F>(state: &AppState, chat_id: i64, msg_id: i32, fut: F)
where
    F: std::future::Future<Output = AppResult<()>> + Send + 'static,
{
    state.tasks.spawn(async move {
        if let Err(err) = fut.await {
            warn!(error = %err, chat_id, msg_id, "error handling offloaded command");
        }
    });
}

async fn get_cached_rep_triggers(
    state: &AppState,
    chat_id: i64,
) -> AppResult<Arc<ChatRepTriggers>> {
    if let Some(cached) = state.rep_triggers.get(&chat_id) {
        return Ok(cached);
    }
    let loaded = Arc::new(rep::get_chat_triggers(state.db.pool(), chat_id).await?);
    state.rep_triggers.insert(chat_id, Arc::clone(&loaded));
    Ok(loaded)
}

async fn get_cached_rating_enabled(state: &AppState, chat_id: i64) -> AppResult<bool> {
    if let Some(cached) = state.rating_enabled.get(&chat_id) {
        return Ok(cached);
    }
    let enabled = rep::is_rating_enabled(state.db.pool(), chat_id).await?;
    state.rating_enabled.insert(chat_id, enabled);
    Ok(enabled)
}

async fn get_cached_gif_enabled(state: &AppState, chat_id: i64) -> AppResult<bool> {
    if let Some(cached) = state.gif_enabled.get(&chat_id) {
        return Ok(cached);
    }
    let enabled = media_pool::is_gif_enabled(state.db.pool(), chat_id).await?;
    state.gif_enabled.insert(chat_id, enabled);
    Ok(enabled)
}

async fn handle_chat_migration(
    state: &AppState,
    old_chat_id: i64,
    new_chat_id: i64,
) -> AppResult<()> {
    if old_chat_id == new_chat_id {
        return Ok(());
    }
    // Lock per-chat pack mutexes in deterministic order while migrating DB state
    let (id_a, id_b) = if old_chat_id < new_chat_id {
        (old_chat_id, new_chat_id)
    } else {
        (new_chat_id, old_chat_id)
    };
    let lock_a = chat_pack_lock(state, id_a);
    let lock_b = chat_pack_lock(state, id_b);
    let _ga = lock_a.lock().await;
    let _gb = lock_b.lock().await;

    membership_deadline(state, async {
        retry_bot_membership(state, old_chat_id, None).await?;
        retry_bot_membership(state, new_chat_id, None).await
    })
    .await?;
    let migrated = archive::migrate_chat_id(state.db.pool(), old_chat_id, new_chat_id).await?;
    state.pending_bot_memberships.remove(&old_chat_id);
    if migrated {
        info!(
            old_chat_id,
            new_chat_id, "migrated chat state after supergroup upgrade"
        );
    }

    // Evict/remap in-memory caches for both IDs so stale group metadata is never served
    for cid in [old_chat_id, new_chat_id] {
        invalidate_chat_caches(state, cid);
    }

    let remapped_users: Vec<i64> = state
        .active_nofuck
        .iter()
        .filter(|entry| entry.key().0 == old_chat_id)
        .map(|entry| entry.key().1)
        .collect();
    for uid in remapped_users {
        state.active_nofuck.remove(&(old_chat_id, uid));
        state.active_nofuck.insert((new_chat_id, uid));
    }
    Ok(())
}

async fn process_message(bot: &AppBot, msg: &Message, state: &AppState) -> AppResult<()> {
    // 0. Handle Telegram group -> supergroup chat_id migration BEFORE ingesting the message!
    if let Some(new_chat_id) = msg.migrate_to_chat_id() {
        handle_chat_migration(state, msg.chat.id.0, new_chat_id.0).await?;
        return Ok(());
    }
    if let Some(old_chat_id) = msg.migrate_from_chat_id() {
        handle_chat_migration(state, old_chat_id.0, msg.chat.id.0).await?;
    }

    let chat_id = msg.chat.id;
    let thread_id = msg.thread_id;
    let is_group = is_group_chat(&msg.chat);
    let text_opt = msg.text().or_else(|| msg.caption());
    let entities = extract_quote_entities(msg);

    // 1. Always ingest message metadata & analytics idempotently in 1 DB round-trip
    ingest_message(msg, text_opt, &entities, None, state).await?;

    if let Some(text) = text_opt {
        check_nofuck_violation(bot, msg, text, &entities, state).await?;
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
                let triggers = get_cached_rep_triggers(state, chat_id.0).await?;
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

                    let notify_chat = get_cached_rating_enabled(state, chat_id.0).await?;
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
            let actor_id = actor.id.0 as i64;
            let target_id = target.id.0 as i64;

            // Fast RAM short-circuit: skip DB when cached toxic holder is None or someone else
            if let Some(cached_holder) = state.toxic_holders.get(&chat_id.0)
                && cached_holder != Some(target_id)
            {
                return Ok(());
            }

            let (roll_knockoff, roll_contagion) = {
                let mut rng = rand::rng();
                (
                    rng.random_range(0u16..10_000),
                    rng.random_range(0u16..10_000),
                )
            };

            // Roll RNG before hitting PostgreSQL on cache miss (skips ~89% of replies outright)
            let could_knockoff = roll_knockoff < state.cfg.toxic.knockoff_bps;
            let could_contagion =
                actor_id != target_id && roll_contagion < state.cfg.toxic.contagion_bps;
            if !could_knockoff && !could_contagion {
                return Ok(());
            }

            let passive = toxic::try_passive_toxic_interaction(
                state.db.pool(),
                chat_id.0,
                actor_id,
                target_id,
                roll_knockoff,
                roll_contagion,
                &state.cfg.toxic,
                Utc::now(),
            )
            .await?;

            match &passive {
                toxic::PassiveToxicOutcome::KnockedOff { .. } => {
                    state.toxic_holders.insert(chat_id.0, None);
                }
                toxic::PassiveToxicOutcome::Contagion { new_toxic_id, .. } => {
                    state.toxic_holders.insert(chat_id.0, Some(*new_toxic_id));
                }
                toxic::PassiveToxicOutcome::None => {}
            }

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

async fn check_nofuck_violation(
    bot: &AppBot,
    msg: &Message,
    text: &str,
    entities: &[QuoteEntity],
    state: &AppState,
) -> AppResult<()> {
    let chat_id = msg.chat.id;
    let thread_id = msg.thread_id;
    let Some(user) = msg.from.as_ref().filter(|user| !user.is_bot) else {
        return Ok(());
    };
    let uid = user.id.0 as i64;
    if !is_group_chat(&msg.chat) {
        return Ok(());
    }
    if !state.active_nofuck.contains(&(chat_id.0, uid))
        || is_slash_command(msg, text)
        || !contains_profanity(text, &extract_profanity_skip_ranges(text, entities))
    {
        return Ok(());
    }

    let violation = nofuck::record_violation(state.db.pool(), chat_id.0, uid, Utc::now()).await?;
    state.active_nofuck.remove(&(chat_id.0, uid));
    if let Some(violation) = violation {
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
    Ok(())
}

fn is_slash_command(msg: &Message, text: &str) -> bool {
    let trimmed = text.trim_start();
    if !trimmed.starts_with('/') {
        return false;
    }
    let offset = text[..text.len() - trimmed.len()].encode_utf16().count();
    parse_command(text, "").is_some()
        || msg
            .entities()
            .or_else(|| msg.caption_entities())
            .is_some_and(|entities| {
                entities.iter().any(|entity| {
                    entity.offset == offset && matches!(entity.kind, MessageEntityKind::BotCommand)
                })
            })
}

async fn process_edited_message(bot: &AppBot, msg: &Message, state: &AppState) -> AppResult<()> {
    let text_opt = msg.text().or_else(|| msg.caption());
    let entities = extract_quote_entities(msg);
    let edited_at = msg.edit_date().copied().unwrap_or_else(Utc::now);

    ingest_message(msg, text_opt, &entities, Some(edited_at), state).await?;
    if let Some(text) = text_opt {
        check_nofuck_violation(bot, msg, text, &entities, state).await?;
    }
    Ok(())
}

async fn ingest_message(
    msg: &Message,
    text: Option<&str>,
    entities: &[QuoteEntity],
    edited_at: Option<DateTime<Utc>>,
    state: &AppState,
) -> AppResult<()> {
    let pool = state.db.pool();
    let chat_id = msg.chat.id.0;
    if state.pending_bot_memberships.contains_key(&chat_id) {
        retry_bot_membership_with_lock(state, chat_id, None).await?;
    }

    // Dirty-checked chat metadata upsert (skips steady-state redundant writes)
    let chat_meta = ChatMeta {
        chat_type: chat_type_str(&msg.chat),
        title: msg.chat.title().map(str::to_owned),
        username: msg.chat.username().map(str::to_owned),
        is_forum: is_forum_chat(&msg.chat),
    };
    let heal_inactive_bot_status = !msg
        .left_chat_member()
        .is_some_and(|user| user.id.0 as i64 == state.bot_user_id)
        && msg.migrate_to_chat_id().is_none();
    let chat_dirty = state
        .known_chats
        .get(&chat_id)
        .is_none_or(|prev| prev != chat_meta);
    if chat_dirty {
        let active_participants = archive::upsert_chat(
            pool,
            chat_id,
            chat_meta.chat_type,
            chat_meta.title.as_deref(),
            chat_meta.username.as_deref(),
            chat_meta.is_forum,
            heal_inactive_bot_status,
        )
        .await?;
        for user_id in active_participants {
            state.active_nofuck.insert((chat_id, user_id));
        }
    }
    if !heal_inactive_bot_status {
        state.known_chats.invalidate(&chat_id);
    } else if chat_dirty {
        state.known_chats.insert(chat_id, chat_meta);
    }

    let mut sender_name_cache = None;
    if let Some(user) = msg.from.as_ref() {
        let uid = user.id.0 as i64;
        let user_meta = UserMeta {
            username: user.username.clone(),
            first_name: user.first_name.clone(),
            last_name: user.last_name.clone(),
            is_bot: user.is_bot,
        };
        let user_dirty = state
            .known_users
            .get(&uid)
            .is_none_or(|prev| prev != user_meta);
        if user_dirty {
            archive::upsert_user(
                pool,
                uid,
                user_meta.username.as_deref(),
                &user_meta.first_name,
                user_meta.last_name.as_deref(),
                user_meta.is_bot,
            )
            .await?;
            state.known_users.insert(uid, user_meta);
        }
        sender_name_cache = Some(user_display_name(user));
    } else if let Some(sc) = msg.sender_chat.as_ref() {
        sender_name_cache = sc.title().map(str::to_owned);
    }

    let (media_type, file_id, file_unique_id) = extract_media_info(msg);
    let entities_json = if entities.is_empty() {
        None
    } else {
        serde_json::to_value(entities).ok()
    };
    let forward_origin = extract_forward_json(msg);
    let special_payload = extract_special_card(msg).and_then(|c| serde_json::to_value(c).ok());
    let media_group_id = msg.media_group_id().map(|g| g.0.as_str());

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
        media_group_id,
        special_payload,
        is_topic_message: msg.is_topic_message,
        created_at: msg.date,
    };

    if let Some(edited_at) = edited_at {
        let edit = EditedMessage {
            message: new_msg,
            edited_at,
        };
        return archive::apply_message_edit(pool, &edit).await;
    }

    // Capture Forum topic names whenever topics are created or renamed
    if let Some(ftc) = msg.forum_topic_created() {
        let tid = msg.thread_id.map(|t| t.0.0).unwrap_or(msg.id.0);
        let _ = archive::upsert_forum_topic(pool, chat_id, tid, &ftc.name).await;
    } else if let Some(fte) = msg.forum_topic_edited()
        && let Some(name) = fte.name.as_deref()
        && let Some(tid) = msg.thread_id.map(|t| t.0.0)
    {
        let _ = archive::upsert_forum_topic(pool, chat_id, tid, name).await;
    }

    // Prepare analytics for non-bot users and commit atomically with message insert (1 round-trip, idempotent)
    let user_id_for_stats = msg
        .from
        .as_ref()
        .filter(|u| !u.is_bot)
        .map(|u| u.id.0 as i64);

    let (tokens, inc) = if user_id_for_stats.is_some() {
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
        (tokens, inc)
    } else {
        (
            std::collections::BTreeMap::new(),
            CounterIncrement::default(),
        )
    };

    let inserted =
        db_stats::ingest_message_and_analytics(pool, &new_msg, user_id_for_stats, &inc, &tokens)
            .await?;

    if inserted {
        state
            .metrics
            .messages_archived_total
            .fetch_add(1, Ordering::Relaxed);

        // Index GIFs & stickers from groups into the per-chat/shared media pool (only on first insert)
        if let Some(uid) = user_id_for_stats
            && is_group_chat(&msg.chat)
        {
            if let Some(anim) = msg.animation() {
                let _ = media_pool::index_media(
                    pool,
                    "gif",
                    &anim.file.unique_id.0,
                    &anim.file.id.0,
                    chat_id,
                    Some(uid),
                )
                .await;
            } else if let Some(st) = msg.sticker() {
                let _ = media_pool::index_media(
                    pool,
                    "sticker",
                    &st.file.unique_id.0,
                    &st.file.id.0,
                    chat_id,
                    Some(uid),
                )
                .await;
                let _ = quotes::record_sticker_usage(
                    pool,
                    chat_id,
                    &st.file.unique_id.0,
                    &st.file.id.0,
                    st.set_name.as_deref(),
                    st.emoji.as_deref(),
                    st.is_animated(),
                    st.is_video(),
                )
                .await;
            }
        }
    }

    Ok(())
}

async fn dispatch_command(
    bot: &AppBot,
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
            let bot_c = bot.clone();
            let state_c = state.clone();
            let msg_id = msg.id;
            spawn_heavy_command(state, chat_id.0, msg_id.0, async move {
                let rank = match state_c.chat_ranks.get(&chat_id.0) {
                    Some(r) => r,
                    None => {
                        let r =
                            db_stats::get_chat_activity_rank(state_c.db.pool(), chat_id.0).await?;
                        state_c.chat_ranks.insert(chat_id.0, r);
                        r
                    }
                };
                let summary =
                    db_stats::get_chat_stats_with_rank(state_c.db.pool(), chat_id.0, Some(rank))
                        .await?;
                send_html(
                    &bot_c,
                    chat_id,
                    thread_id,
                    Some(msg_id),
                    &format_chat_stat(&summary),
                )
                .await?;
                Ok(())
            });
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
            let bot_c = bot.clone();
            let state_c = state.clone();
            let msg_id = msg.id;
            spawn_heavy_command(state, chat_id.0, msg_id.0, async move {
                send_chat_action(&bot_c, chat_id, thread_id, ChatAction::Typing).await;
                let now = Utc::now();
                let threads =
                    compute_hot_threads_24h(state_c.db.pool(), chat_id.0, now, 10).await?;
                let html = format_hot_threads(chat_id.0, &threads, now);
                send_html(&bot_c, chat_id, thread_id, Some(msg_id), &html).await?;
                Ok(())
            });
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
            let holder = curr.and_then(|s| s.current_user_id);
            state.toxic_holders.insert(chat_id.0, holder);
            let reply = match holder {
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
            let uid = user.id.0 as i64;
            let now = Utc::now();
            let outcome = nofuck::start_or_status(state.db.pool(), chat_id.0, uid, now).await?;
            state.active_nofuck.insert((chat_id.0, uid));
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
            state.rating_enabled.insert(chat_id.0, enabled);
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
                    let triggers = get_cached_rep_triggers(state, chat_id.0).await?;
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
                    let triggers = get_cached_rep_triggers(state, chat_id.0).await?;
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
                    state
                        .rep_triggers
                        .insert(chat_id.0, Arc::new(updated.clone()));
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
                    state
                        .rep_triggers
                        .insert(chat_id.0, Arc::new(updated.clone()));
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
        BotCommand::Anek => {
            let bot_c = bot.clone();
            let state_c = state.clone();
            let msg_id = msg.id;
            spawn_heavy_command(state, chat_id.0, msg_id.0, async move {
                send_chat_action(&bot_c, chat_id, thread_id, ChatAction::Typing).await;
                match jokes::get_random_anekdot(state_c.db.pool(), &state_c.http).await? {
                    Some(joke) => {
                        send_html(
                            &bot_c,
                            chat_id,
                            thread_id,
                            Some(msg_id),
                            &jokes::format_anekdot_html(&joke),
                        )
                        .await?;
                    }
                    None => {
                        send_html(
                            &bot_c,
                            chat_id,
                            thread_id,
                            Some(msg_id),
                            "Не удалось загрузить анекдот с anekdot.ru — попробуйте чуть позже.",
                        )
                        .await?;
                    }
                }
                Ok(())
            });
        }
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
            let bot_c = bot.clone();
            let state_c = state.clone();
            let msg_id = msg.id;
            let topic = args.to_owned();
            spawn_heavy_command(state, chat_id.0, msg_id.0, async move {
                send_chat_action(&bot_c, chat_id, thread_id, ChatAction::Typing).await;
                match jokes::generate_ai_joke(
                    &state_c.llm_http,
                    &state_c.cfg.llm,
                    &state_c.llm_cooldowns,
                    uid,
                    Some(&topic),
                )
                .await
                {
                    AiJokeOutcome::Joke(j) => {
                        send_html(&bot_c, chat_id, thread_id, Some(msg_id), &escape_html(&j))
                            .await?;
                    }
                    AiJokeOutcome::NotConfigured => {
                        send_html(
                            &bot_c,
                            chat_id,
                            thread_id,
                            Some(msg_id),
                            "ИИ-анекдоты пока не настроены (не задан LLM_API_KEY).",
                        )
                        .await?;
                    }
                    AiJokeOutcome::Cooldown(secs) => {
                        send_html(
                            &bot_c,
                            chat_id,
                            thread_id,
                            Some(msg_id),
                            &format!("Подождите {secs} сек. перед следующим ИИ-анекдотом ⏳"),
                        )
                        .await?;
                    }
                    AiJokeOutcome::UpstreamError(err) => {
                        state_c
                            .metrics
                            .llm_errors_total
                            .fetch_add(1, Ordering::Relaxed);
                        warn!(error = %err, "LLM joke request failed");
                        send_html(
                            &bot_c,
                            chat_id,
                            thread_id,
                            Some(msg_id),
                            "Нейросеть временно не ответила, попробуйте еще раз позже.",
                        )
                        .await?;
                    }
                }
                Ok(())
            });
        }
        BotCommand::Gif | BotCommand::Gfi => {
            if !is_group {
                return Ok(());
            }
            if !get_cached_gif_enabled(state, chat_id.0).await? {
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
            let bot_c = bot.clone();
            let state_c = state.clone();
            let msg_id = msg.id;
            spawn_heavy_command(state, chat_id.0, msg_id.0, async move {
                let pool_scope = (!state_c.cfg.storage.is_global_media_pool()).then_some(chat_id.0);
                let items =
                    media_pool::fetch_gifs(state_c.db.pool(), pool_scope, approved_only, count)
                        .await?;
                if items.is_empty() {
                    let empty_msg = if approved_only {
                        "Одобренных гифок пока нет. Используйте /gfi и оцените понравившиеся ответом «+»."
                    } else {
                        "Непросмотренных гифок пока нет — отправьте пару GIF в чат, и пул начнет наполняться!"
                    };
                    send_html(&bot_c, chat_id, thread_id, Some(msg_id), empty_msg).await?;
                    return Ok(());
                }
                // Send sequentially (Telegram Bot API forbids animations in sendMediaGroup) with gentle pacing
                for (idx, item) in items.iter().enumerate() {
                    if idx > 0 {
                        tokio::time::sleep(Duration::from_millis(220)).await;
                    }
                    let mut req = bot_c.send_animation(
                        chat_id,
                        InputFile::file_id(teloxide::types::FileId(item.file_id.clone())),
                    );
                    if let Some(tid) = thread_id {
                        req = req.message_thread_id(tid);
                    }
                    if idx == 0 {
                        req = req.reply_parameters(
                            ReplyParameters::new(msg_id).allow_sending_without_reply(),
                        );
                    }
                    let sent = match req.await {
                        Ok(m) => Some(m),
                        Err(err) if thread_id.is_some() && is_thread_not_found(&err) => bot_c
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
                            state_c.db.pool(),
                            chat_id.0,
                            m.id.0,
                            item.id,
                        )
                        .await;
                    }
                }
                Ok(())
            });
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
            state.gif_enabled.insert(chat_id.0, enabled);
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
            let bot_c = bot.clone();
            let state_c = state.clone();
            let msg_id = msg.id;
            spawn_heavy_command(state, chat_id.0, msg_id.0, async move {
                let pool_scope = (!state_c.cfg.storage.is_global_media_pool()).then_some(chat_id.0);
                let items =
                    media_pool::fetch_stickers(state_c.db.pool(), pool_scope, frequent, count)
                        .await?;
                if items.is_empty() {
                    send_html(
                        &bot_c,
                        chat_id,
                        thread_id,
                        Some(msg_id),
                        "Подходящих стикеров в пуле пока нет — отправляйте стикеры в чат!",
                    )
                    .await?;
                    return Ok(());
                }
                for (idx, item) in items.iter().enumerate() {
                    if idx > 0 {
                        tokio::time::sleep(Duration::from_millis(220)).await;
                    }
                    let mut req = bot_c.send_sticker(
                        chat_id,
                        InputFile::file_id(teloxide::types::FileId(item.file_id.clone())),
                    );
                    if let Some(tid) = thread_id {
                        req = req.message_thread_id(tid);
                    }
                    let sent = match req.await {
                        Ok(m) => Some(m),
                        Err(err) if thread_id.is_some() && is_thread_not_found(&err) => bot_c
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
                            state_c.db.pool(),
                            chat_id.0,
                            m.id.0,
                            item.id,
                        )
                        .await;
                    }
                }
                Ok(())
            });
        }
        BotCommand::Rule => {
            if is_group {
                send_html(
                    bot,
                    chat_id,
                    thread_id,
                    Some(msg.id),
                    "Команда /rule работает только в личном чате с ботом.",
                )
                .await?;
                return Ok(());
            }
            let Some(dir) = state.cfg.storage.rule_audio_dir.clone() else {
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
            let uid = user.id.0 as i64;
            let bot_c = bot.clone();
            let state_c = state.clone();
            let msg_id = msg.id;
            spawn_heavy_command(state, chat_id.0, msg_id.0, async move {
                send_chat_action(&bot_c, chat_id, thread_id, ChatAction::UploadVoice).await;
                let mut files = Vec::new();
                if let Ok(mut rd) = tokio::fs::read_dir(&dir).await {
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
                match media_pool::find_next_unseen_rule_episode(state_c.db.pool(), uid, &files)
                    .await?
                {
                    Some(filename) => {
                        let full_path = dir.join(&filename);
                        let mut req = bot_c.send_audio(chat_id, InputFile::file(full_path.clone()));
                        if let Some(tid) = thread_id {
                            req = req.message_thread_id(tid);
                        }
                        match req.await {
                            Ok(_) => {}
                            Err(err) if thread_id.is_some() && is_thread_not_found(&err) => {
                                bot_c
                                    .send_audio(chat_id, InputFile::file(full_path))
                                    .await?;
                            }
                            Err(err) => return Err(err.into()),
                        }
                        media_pool::mark_rule_episode_sent(state_c.db.pool(), uid, &filename)
                            .await?;
                    }
                    None => {
                        send_html(
                            &bot_c,
                            chat_id,
                            thread_id,
                            Some(msg_id),
                            "Вы уже прослушали все доступные выпуски «Говорим по-русски» (или каталог пуст).",
                        )
                        .await?;
                    }
                }
                Ok(())
            });
        }
        BotCommand::Quote => {
            let bot_c = bot.clone();
            let state_c = state.clone();
            let msg_c = msg.clone();
            let args_c = args.to_owned();
            spawn_heavy_command(state, chat_id.0, msg.id.0, async move {
                if msg_c.reply_to_message().is_some() {
                    send_chat_action(&bot_c, chat_id, thread_id, ChatAction::UploadPhoto).await;
                }
                handle_quote_command(&bot_c, &state_c, &msg_c, &args_c).await
            });
        }
        BotCommand::QuoteSave => {
            let bot_c = bot.clone();
            let state_c = state.clone();
            let msg_c = msg.clone();
            let args_c = args.to_owned();
            spawn_heavy_command(state, chat_id.0, msg.id.0, async move {
                if msg_c.reply_to_message().is_some() {
                    send_chat_action(&bot_c, chat_id, thread_id, ChatAction::UploadPhoto).await;
                }
                handle_quote_save(&bot_c, &state_c, &msg_c, &args_c).await
            });
        }
        BotCommand::QuoteDelete => {
            let bot_c = bot.clone();
            let state_c = state.clone();
            let msg_c = msg.clone();
            spawn_heavy_command(state, chat_id.0, msg.id.0, async move {
                handle_quote_delete(&bot_c, &state_c, &msg_c).await
            });
        }
        BotCommand::QuotePack => {
            let bot_c = bot.clone();
            let state_c = state.clone();
            let msg_c = msg.clone();
            let args_c = args.to_owned();
            spawn_heavy_command(state, chat_id.0, msg.id.0, async move {
                handle_quote_pack_command(&bot_c, &state_c, &msg_c, &args_c).await
            });
        }
        BotCommand::QuotePosition => {
            let bot_c = bot.clone();
            let state_c = state.clone();
            let msg_c = msg.clone();
            let args_c = args.to_owned();
            spawn_heavy_command(state, chat_id.0, msg.id.0, async move {
                handle_quote_position(&bot_c, &state_c, &msg_c, &args_c).await
            });
        }
        BotCommand::QuoteTop => {
            let bot_c = bot.clone();
            let state_c = state.clone();
            let msg_c = msg.clone();
            let args_c = args.to_owned();
            spawn_heavy_command(state, chat_id.0, msg.id.0, async move {
                handle_sticker_top_command(&bot_c, &state_c, &msg_c, &args_c).await
            });
        }
        BotCommand::QuoteSettings => {
            handle_qsettings_command(bot, state, msg).await?;
        }
    }

    Ok(())
}

async fn handle_me_command(bot: &AppBot, state: &AppState, msg: &Message) -> AppResult<()> {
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
    bot: &AppBot,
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

    match &outcome {
        toxic::ToxicNominationOutcome::SelfNominated { .. }
        | toxic::ToxicNominationOutcome::Backfired { .. } => {
            state
                .toxic_holders
                .insert(msg.chat.id.0, Some(actor.id.0 as i64));
        }
        toxic::ToxicNominationOutcome::Assigned { target_id }
        | toxic::ToxicNominationOutcome::Stolen { target_id, .. }
        | toxic::ToxicNominationOutcome::TargetIsAlreadyToxic { target_id } => {
            state.toxic_holders.insert(msg.chat.id.0, Some(*target_id));
        }
        toxic::ToxicNominationOutcome::ActorIsAlreadyToxic => {
            state
                .toxic_holders
                .insert(msg.chat.id.0, Some(actor.id.0 as i64));
        }
        toxic::ToxicNominationOutcome::Cooldown { .. } => {}
    }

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

#[cfg(test)]
mod tests {
    use super::{classify_bot_membership, is_inactive_bot_status};
    use serde_json::json;
    use teloxide::types::ChatMemberKind;

    #[test]
    fn classifies_bot_membership() {
        let restricted = json!({
            "status": "restricted", "until_date": 0, "is_member": true,
            "can_send_messages": true, "can_send_audios": false,
            "can_send_documents": false, "can_send_photos": false,
            "can_send_videos": false, "can_send_video_notes": false,
            "can_send_voice_notes": false, "can_send_other_messages": false,
            "can_add_web_page_previews": false, "can_change_info": false,
            "can_invite_users": false, "can_pin_messages": false,
            "can_manage_topics": false, "can_send_polls": false
        });
        let mut restricted_non_member = restricted.clone();
        restricted_non_member["is_member"] = json!(false);
        let cases = [
            (
                json!({"status": "creator", "is_anonymous": false}),
                ("administrator", true),
                false,
            ),
            (
                json!({
                    "status": "administrator", "is_anonymous": false, "can_be_edited": true,
                    "can_manage_chat": true, "can_change_info": true, "can_delete_messages": true,
                    "can_manage_video_chats": false, "can_invite_users": true,
                    "can_restrict_members": true, "can_promote_members": false
                }),
                ("administrator", true),
                false,
            ),
            (json!({"status": "member"}), ("member", false), false),
            (restricted, ("restricted", false), false),
            (restricted_non_member, ("left", false), true),
            (json!({"status": "left"}), ("left", false), true),
            (
                json!({"status": "kicked", "until_date": 0}),
                ("kicked", false),
                true,
            ),
        ];
        for (payload, expected, inactive) in cases {
            let kind: ChatMemberKind = serde_json::from_value(payload).unwrap();
            let membership = classify_bot_membership(&kind);
            assert_eq!(membership, expected);
            assert_eq!(is_inactive_bot_status(membership.0), inactive);
        }
    }
}
