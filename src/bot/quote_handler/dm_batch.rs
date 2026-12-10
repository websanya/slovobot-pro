use std::time::{Duration, Instant};

use dashmap::mapref::entry::Entry;
use futures_util::stream::{self, StreamExt};
use teloxide::prelude::*;
use tokio::task::AbortHandle;
use tracing::warn;

use crate::bot::{AppBot, AppState};
use crate::db::archive::ArchivedMessage;
use crate::db::quotes::{self, QuoteSettings};
use crate::error::AppResult;
use crate::render::{QuoteBackdrop, QuoteBubbleStyle, QuoteOutputFormat};

use super::render::{HydrateOptions, hydrate_bubbles, message_to_archived, render_and_send_quote};

pub struct PendingForwardBatch {
    pub items: Vec<ArchivedMessage>,
    pub first_seen: Instant,
    pub timer: AbortHandle,
    pub last_msg_id: teloxide::types::MessageId,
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
        state.metrics.record_app_error(&err);
        warn!(
            target: super::LOG_TARGET,
            error = %err,
            chat_id = chat_id.0,
            "failed rendering DM forwarded quote batch"
        );
    }
}
