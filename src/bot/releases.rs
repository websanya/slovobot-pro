use std::time::Duration;

use sqlx::PgPool;
use sqlx::postgres::{PgAdvisoryLock, PgAdvisoryLockKey};
use teloxide::RequestError;
use teloxide::types::ChatId;
use tracing::warn;

use crate::bot::telegram::send_html;
use crate::bot::{AppBot, AppState};
use crate::error::{AppError, AppResult};
use crate::features::text::escape_html;

const CHANGELOG: &str = include_str!("../../CHANGELOG.md");
const CHANGELOG_LINK: &str = "<a href=\"https://github.com/websanya/slovobot-pro/blob/main/CHANGELOG.md\">Полный список изменений</a>";

fn version_parts(version: &str) -> Option<[i32; 3]> {
    let mut parts = version.split('.');
    let version = [
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ];
    if parts.next().is_some() {
        return None;
    }
    Some(version)
}

fn releases() -> impl Iterator<Item = (&'static str, &'static str)> {
    CHANGELOG.split("\n## [").skip(1).filter_map(|section| {
        let (heading, notes) = section.split_once('\n')?;
        let (version, _) = heading.split_once(']')?;
        version_parts(version)?;
        Some((version, notes))
    })
}

fn append_release(reply: &mut String, version: &str, notes: &str) {
    reply.push_str(&format!("<b>v{}</b>\n", escape_html(version)));
    for note in notes
        .lines()
        .filter_map(|line| line.strip_prefix("- "))
        .take(5)
    {
        let note: String = note.chars().take(120).collect();
        reply.push_str(&format!("• {}\n", escape_html(&note)));
    }
    reply.push('\n');
}

pub fn changelog_reply() -> String {
    let mut reply = String::new();
    for (version, notes) in releases().take(2) {
        append_release(&mut reply, version, notes);
    }
    reply.push_str(CHANGELOG_LINK);
    reply
}

pub async fn set_subscription(pool: &PgPool, chat_id: ChatId, enabled: bool) -> AppResult<()> {
    let current = current_version()?;
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(chat_id.0)
        .execute(&mut *tx)
        .await?;
    let updated = sqlx::query(
        "UPDATE chats
         SET release_notifications = $2,
             release_notification_version = CASE WHEN $2 AND NOT release_notifications
                 THEN GREATEST(release_notification_version, $3)
                 ELSE COALESCE(release_notification_version, $3) END
         WHERE chat_id = $1",
    )
    .bind(chat_id.0)
    .bind(enabled)
    .bind(&current[..])
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    if updated.rows_affected() == 0 {
        return Err(sqlx::Error::RowNotFound.into());
    }
    Ok(())
}

fn current_version() -> AppResult<[i32; 3]> {
    version_parts(env!("CARGO_PKG_VERSION"))
        .ok_or_else(|| AppError::Config("release notifications require a stable version".into()))
}

pub async fn announce_releases(bot: &AppBot, state: &AppState) -> AppResult<bool> {
    let pool = state.db.pool();
    let current = current_version()?;
    let subscribed = sqlx::query_as::<_, (i64, Vec<i32>)>(
        "SELECT chat_id, release_notification_version FROM chats
         WHERE release_notifications AND bot_status NOT IN ('left', 'kicked')
         AND release_notification_version < $1 ORDER BY chat_id",
    )
    .bind(&current[..])
    .fetch_all(pool)
    .await?;
    if subscribed.is_empty() {
        return Ok(false);
    }

    let mut pending = releases()
        .filter_map(|(label, notes)| Some((version_parts(label)?, label, notes)))
        .filter(|(version, _, _)| *version <= current)
        .collect::<Vec<_>>();
    pending.sort_unstable_by_key(|(version, _, _)| *version);

    let mut needs_retry = false;
    for (chat_id, mut checkpoint) in subscribed {
        for (version, label, notes) in &pending {
            if state.shutdown.is_cancelled() {
                return Ok(false);
            }
            if &version[..] <= checkpoint.as_slice() {
                continue;
            }
            let mut reply = String::from("Вышел новый релиз бота\n\n");
            append_release(&mut reply, label, notes);
            reply.push_str(CHANGELOG_LINK);

            // Use the same key as chat migration so it cannot copy a claim that Telegram rejects
            // for the old group ID. The lock spans the committed claim and the bounded API call.
            let lock = PgAdvisoryLock::with_key(PgAdvisoryLockKey::BigInt(chat_id));
            let mut connection = lock.acquire(pool.acquire().await?).await?;
            let claimed = sqlx::query(
                "UPDATE chats SET release_notification_version = $2
                 WHERE chat_id = $1 AND release_notifications AND bot_status NOT IN ('left', 'kicked')
                 AND release_notification_version = $3",
            )
            .bind(chat_id)
            .bind(&version[..])
            .bind(&checkpoint)
            .execute(&mut *connection)
            .await?;
            if claimed.rows_affected() == 0 {
                connection.release_now().await?;
                needs_retry = true;
                break;
            }
            // Telegram doesn't offer an idempotency key. Keep the claim if delivery is ambiguous.
            let result = tokio::time::timeout(
                Duration::from_secs(10),
                send_html(bot, &state.metrics, ChatId(chat_id), None, None, &reply),
            )
            .await;
            let rejected = matches!(
                &result,
                Ok(Err(AppError::Telegram(
                    RequestError::MigrateToChatId(_) | RequestError::RetryAfter(_)
                )))
            );
            match result {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    if let AppError::Telegram(error) = &error {
                        state.metrics.record_telegram_error(error);
                    }
                    warn!(
                        chat_id,
                        release = label,
                        error_kind = error.kind_str(),
                        "release notification failed"
                    );
                }
                Err(_) => warn!(chat_id, release = label, "release notification timed out"),
            }
            if rejected {
                sqlx::query(
                    "UPDATE chats SET release_notification_version = $2 WHERE chat_id = $1
                     AND release_notifications AND release_notification_version = $3",
                )
                .bind(chat_id)
                .bind(&checkpoint)
                .bind(&version[..])
                .execute(&mut *connection)
                .await?;
                connection.release_now().await?;
                needs_retry = true;
                break;
            }
            connection.release_now().await?;
            checkpoint = version.to_vec();
        }
    }
    Ok(needs_retry)
}
