mod commands;
mod ingest;
mod lifecycle;

pub use ingest::{handle_edited_message, handle_message};
pub use lifecycle::{PendingBotMembership, handle_my_chat_member};

use std::sync::Arc;
use std::sync::atomic::Ordering;

use teloxide::prelude::*;
use tracing::warn;

use crate::bot::quote_handler::{
    handle_qpack_callback, handle_qsettings_callback, handle_qtop_callback,
};
use crate::bot::{AppBot, AppState};
use crate::db::media_pool;
use crate::db::rep::{self, ChatRepTriggers};
use crate::error::AppResult;

// Keep tracing filters on the original module target.
const LOG_TARGET: &str = module_path!();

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
        state.metrics.record_app_error(&err);
        warn!(error = %err, "error handling callback query");
    }
    Ok(())
}

fn spawn_heavy_command<F>(state: &AppState, chat_id: i64, msg_id: i32, fut: F)
where
    F: std::future::Future<Output = AppResult<()>> + Send + 'static,
{
    let metrics = Arc::clone(&state.metrics);
    state.tasks.spawn(async move {
        if let Err(err) = fut.await {
            metrics.record_app_error(&err);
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
