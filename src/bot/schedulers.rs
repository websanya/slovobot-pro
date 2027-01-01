//! Фоновые планировщики v1.5:
//! - Ежедневный авторозыгрыш («Человек дня» / «Пидор дня») в заданный час чата (по умолчанию 12:00).
//! - Еженедельный дайджест чата по воскресеньям в 20:00 по времени чата (тихие чаты пропускаются).

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::{StreamExt, stream};

use chrono::{DateTime, NaiveDate, Utc};
use sqlx::FromRow;
use teloxide::payloads::EditMessageReplyMarkupSetters;
use teloxide::prelude::Requester;
#[cfg(feature = "daily")]
use teloxide::types::InlineKeyboardButton;
use teloxide::types::{ChatId, InlineKeyboardMarkup, MessageId, ThreadId};
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::bot::modules::ChatModules;
use crate::bot::telegram::send_content_html;
use crate::bot::{AppBot, AppState};
use crate::error::AppResult;
use crate::features::ai_summary::{SummaryRunOptions, map_primary_error_class};
use crate::features::text::{escape_html, format_number, plural_ru};

const MIN_WEEKLY_DIGEST_MESSAGES: i64 = 10;
pub(crate) const MIN_DAILY_SUMMARY_MESSAGES: i64 = 5;
const SCHEDULER_BATCH_LIMIT: i64 = 100;

/// Пауза фонового повтора объявления после явного освобождения lease (ошибка доставки).
#[cfg(feature = "daily")]
const AUTODRAW_RETRY_COOLDOWN_SECS: i32 = 600;

// Quiet-chat gating must work even when the optional Stats module is disabled.
pub(crate) async fn count_report_messages(
    pool: &sqlx::PgPool,
    chat_id: i64,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    stats_enabled: bool,
) -> sqlx::Result<i64> {
    // When showing Stats, use the same population as the member ranking. In
    // particular, don't report messages from periods when collection was off.
    if stats_enabled && cfg!(feature = "stats") {
        return sqlx::query_scalar(
            "SELECT COUNT(*) FROM messages
             WHERE chat_id = $1 AND created_at >= $2 AND created_at < $3 AND analytics_counted",
        )
        .bind(chat_id)
        .bind(start)
        .bind(end)
        .fetch_one(pool)
        .await;
    }
    sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM messages m
         JOIN users u ON u.user_id = m.user_id
         WHERE m.chat_id = $1 AND m.created_at >= $2 AND m.created_at < $3
           AND m.forward_origin IS NULL AND NOT m.migrated_history AND NOT u.is_bot",
    )
    .bind(chat_id)
    .bind(start)
    .bind(end)
    .fetch_one(pool)
    .await
}

fn home_thread(raw: Option<i64>) -> Option<ThreadId> {
    raw.and_then(|v| i32::try_from(v).ok())
        .filter(|v| *v > 0)
        .map(|v| ThreadId(MessageId(v)))
}

enum MigratingSendOutcome {
    Sent {
        effective_chat_id: i64,
    },
    DuplicateSkipped,
    Failed {
        err: crate::error::AppError,
        effective_chat_id: i64,
        migration_failed: bool,
    },
}

/// Sends a scheduler digest/summary with transparent `migrate_to_chat_id` handling: on
/// `RequestError::MigrateToChatId(new_id)`, migrates DB/cache state and retries ONCE against
/// `new_id` with the exact same HTML payload (no second LLM call) and `thread_id = None`.
#[allow(clippy::too_many_arguments)]
async fn send_content_html_migrating(
    bot: &AppBot,
    state: &AppState,
    chat_id: i64,
    thread_id: Option<ThreadId>,
    html: &str,
    reply_markup: Option<InlineKeyboardMarkup>,
    ttl: Duration,
    handled: &mut HashSet<i64>,
) -> MigratingSendOutcome {
    match crate::bot::telegram::send_content_html_with_ttl(
        bot,
        state,
        ChatId(chat_id),
        thread_id,
        None,
        html,
        ttl,
    )
    .await
    {
        Ok(sent) => {
            attach_scheduler_inline_keyboard(bot, ChatId(chat_id), sent.id, reply_markup).await;
            handled.insert(chat_id);
            MigratingSendOutcome::Sent {
                effective_chat_id: chat_id,
            }
        }
        Err(crate::error::AppError::Telegram(teloxide::RequestError::MigrateToChatId(new_id))) => {
            warn!(
                old_chat_id = chat_id,
                new_chat_id = new_id.0,
                "chat upgraded to supergroup during scheduler send; migrating"
            );
            let migration_failed = if let Err(err) =
                crate::bot::handlers::handle_chat_migration(state, chat_id, new_id.0).await
            {
                warn!(
                    old_chat_id = chat_id,
                    new_chat_id = new_id.0,
                    error = %err,
                    "handle_chat_migration failed after migrate_to_chat_id"
                );
                true
            } else {
                false
            };
            let duplicate = handled.contains(&new_id.0);
            handled.insert(chat_id);
            handled.insert(new_id.0);
            if duplicate {
                return MigratingSendOutcome::DuplicateSkipped;
            }
            match crate::bot::telegram::send_content_html_with_ttl(
                bot, state, new_id, None, None, html, ttl,
            )
            .await
            {
                Ok(sent) => {
                    attach_scheduler_inline_keyboard(bot, new_id, sent.id, reply_markup).await;
                    MigratingSendOutcome::Sent {
                        effective_chat_id: new_id.0,
                    }
                }
                Err(err) => MigratingSendOutcome::Failed {
                    err,
                    effective_chat_id: new_id.0,
                    migration_failed,
                },
            }
        }
        Err(err) => MigratingSendOutcome::Failed {
            err,
            effective_chat_id: chat_id,
            migration_failed: false,
        },
    }
}

async fn attach_scheduler_inline_keyboard(
    bot: &AppBot,
    chat_id: ChatId,
    message_id: MessageId,
    reply_markup: Option<InlineKeyboardMarkup>,
) {
    let Some(kb) = reply_markup else {
        return;
    };
    if let Err(err) = bot
        .edit_message_reply_markup(chat_id, message_id)
        .reply_markup(kb)
        .await
    {
        warn!(
            chat_id = chat_id.0,
            message_id = message_id.0,
            error = %err,
            "failed attaching inline keyboard to scheduler message"
        );
    }
}

async fn daily_badge_summary_markup(
    state: &AppState,
    chat_id: i64,
    local_date: NaiveDate,
) -> Option<InlineKeyboardMarkup> {
    #[cfg(feature = "daily")]
    {
        match crate::db::daily_games::list_date_revealed_badges(
            state.db.pool(),
            chat_id,
            local_date,
        )
        .await
        {
            Ok(badges) if !badges.is_empty() => {
                return Some(InlineKeyboardMarkup::new(vec![vec![
                    InlineKeyboardButton::callback(
                        "🏅 Бейджи дня",
                        format!("dg:badges:{local_date}"),
                    ),
                ]]));
            }
            Ok(_) => {}
            Err(err) => {
                warn!(
                    chat_id,
                    error = %err,
                    "failed looking up daily badge file ids for summary button"
                );
            }
        }
    }
    #[cfg(not(feature = "daily"))]
    let _ = (state, chat_id, local_date);
    None
}

/// Запускает фоновую задачу планировщиков (тик каждые 60 секунд до отмены `shutdown`).
pub fn spawn_background_schedulers(bot: AppBot, state: AppState, shutdown: CancellationToken) {
    state.tasks.clone().spawn(async move {
        // Небольшая задержка после старта, чтобы бот успел завершить инициализацию.
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = state.shutdown.cancelled() => return,
            _ = tokio::time::sleep(Duration::from_secs(30)) => {}
        }
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut tick_count: u64 = 0;
        let mut oauth_relogin_alerted = false;
        let mut active_pairs_cursor: (i64, i64) = (i64::MIN, i64::MIN);
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = state.shutdown.cancelled() => break,
                _ = interval.tick() => {
                    let now = Utc::now();
                    if tick_count.is_multiple_of(60) {
                        run_openai_oauth_health_tick(&bot, &state, &mut oauth_relogin_alerted).await;
                    }
                    if tick_count.is_multiple_of(15) {
                        enqueue_recently_active_achievements(&state, &mut active_pairs_cursor).await;
                    }
                    tick_count = tick_count.wrapping_add(1);
                    #[cfg(feature = "daily")]
                    match run_daily_autodraw_tick(&bot, &state, now).await {
                        Ok(_) => state.metrics.record_job_success(crate::observability::ScheduledJob::DailyGames),
                        Err(err) => warn!(error = %err, "daily autodraw scheduler tick failed"),
                    }
                    match run_weekly_digest_tick(&bot, &state, now).await {
                        Ok(_) => state.metrics.record_job_success(crate::observability::ScheduledJob::WeeklyDigest),
                        Err(err) => warn!(error = %err, "weekly digest scheduler tick failed"),
                    }
                    #[cfg(feature = "stats")]
                    match run_weekly_mat_quiz_tick(&bot, &state, now).await {
                        Ok(_) => state.metrics.record_job_success(crate::observability::ScheduledJob::WeeklyMatQuiz),
                        Err(err) => warn!(error = %err, "weekly mat quiz scheduler tick failed"),
                    }
                    match run_daily_summary_tick(&bot, &state, now).await {
                        Ok(_) => state.metrics.record_job_success(crate::observability::ScheduledJob::DailySummary),
                        Err(err) => warn!(error = %err, "daily summary scheduler tick failed"),
                    }
                    #[cfg(feature = "miniapp")]
                    if state.cfg.webapp.enabled
                        && let Err(err) = run_daily_quiz_summary_tick(&bot, &state, now).await
                    {
                        warn!(error = %err, "daily quiz summary scheduler tick failed");
                    }
                    #[cfg(feature = "reputation")]
                    if let Err(err) = crate::bot::tag_votes::run_tag_votes_expiry_tick(&bot, &state, now).await {
                        warn!(error = %err, "tag votes expiry scheduler tick failed");
                    }
                    #[cfg(feature = "challenges")]
                    if let Err(err) = crate::bot::taboo::run_taboo_rounds_expiry_tick(&bot, &state, now).await {
                        warn!(error = %err, "taboo rounds expiry scheduler tick failed");
                    }
                }
            }
        }
    });
}

/// Запускает фоновый воркер Контура A достижений (тик 45 сек, <= 64 пар, параллельность <= 2).
pub fn spawn_achievements_worker(bot: AppBot, state: AppState, shutdown: CancellationToken) {
    const RARE_SENT_BACKOFF: Duration = Duration::from_secs(24 * 3600);
    const RARE_FAILED_BACKOFF: Duration = Duration::from_secs(30 * 60);

    state.tasks.clone().spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(45));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut rare_chat_backoff: std::collections::HashMap<i64, std::time::Instant> =
            std::collections::HashMap::new();
        let mut tick: u64 = 0;
        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                _ = shutdown.cancelled() => break,
                _ = state.shutdown.cancelled() => break,
            }
            tick = tick.wrapping_add(1);
            let pool = state.db.pool();

            // Self-heal backfill if startup run failed transiently (e.g. concurrent chat delete).
            if tick.is_multiple_of(10)
                && !crate::db::achievements::is_backfill_completed(pool)
                    .await
                    .unwrap_or(false)
                && let Err(err) = crate::db::achievements::run_achievements_backfill(
                    pool,
                    Some(shutdown.clone()),
                )
                .await
            {
                warn!(error = %err, "achievements backfill retry failed");
            }

            let batch: Vec<(i64, i64)> = state
                .achievement_dirty
                .iter()
                .take(64)
                .map(|r| *r.key())
                .collect();
            for pair in &batch {
                state.achievement_dirty.remove(pair);
            }
            for chunk in batch.chunks(2) {
                match chunk {
                    [(c1, u1), (c2, u2)] => {
                        let (r1, r2) = tokio::join!(
                            crate::db::achievements::sync_user(pool, *c1, *u1, false),
                            crate::db::achievements::sync_user(pool, *c2, *u2, false),
                        );
                        if let Err(err) = r1 {
                            warn!(chat_id = *c1, user_id = *u1, error = %err, "achievements sync_user failed");
                        }
                        if let Err(err) = r2 {
                            warn!(chat_id = *c2, user_id = *u2, error = %err, "achievements sync_user failed");
                        }
                    }
                    [(c1, u1)] => {
                        if let Err(err) =
                            crate::db::achievements::sync_user(pool, *c1, *u1, false).await
                        {
                            warn!(chat_id = *c1, user_id = *u1, error = %err, "achievements sync_user failed");
                        }
                    }
                    _ => {}
                }
            }

            if matches!(
                crate::db::achievements::is_backfill_completed(pool).await,
                Ok(true)
            ) {
                let now_inst = std::time::Instant::now();
                rare_chat_backoff.retain(|_, until| now_inst < *until);
                let mut handled_chat_ids = HashSet::new();
                let chats = match crate::db::achievements::list_pending_rare_chats(pool).await {
                    Ok(c) => c,
                    Err(err) => {
                        warn!(error = %err, "failed listing pending rare achievement chats");
                        continue;
                    }
                };
                let due_chats: Vec<i64> = chats
                    .into_iter()
                    .filter(|c| !rare_chat_backoff.contains_key(c))
                    .take(10)
                    .collect();
                for cid in due_chats {
                    if shutdown.is_cancelled() || state.shutdown.is_cancelled() {
                        break;
                    }
                    let ann = match crate::db::achievements::list_pending_rare_announcement(
                        pool, cid,
                    )
                    .await
                    {
                        Ok(Some(a)) => a,
                        Ok(None) => continue,
                        Err(err) => {
                            warn!(chat_id = cid, error = %err, "failed loading rare achievement");
                            continue;
                        }
                    };
                    let Some(html) = crate::features::achievements::render_rare_post(&ann) else {
                        continue;
                    };
                    let thread_opt: Option<Option<i64>> = match sqlx::query_scalar(
                        "SELECT home_thread_id FROM chats WHERE chat_id = $1",
                    )
                    .bind(cid)
                    .fetch_optional(pool)
                    .await
                    {
                        Ok(v) => v,
                        Err(err) => {
                            warn!(chat_id = cid, error = %err, "failed reading home_thread_id for rare post");
                            rare_chat_backoff.insert(cid, now_inst + RARE_FAILED_BACKOFF);
                            continue;
                        }
                    };
                    let tid = home_thread(thread_opt.flatten());
                    let items = [(ann.user_id, ann.achievement_id, ann.level)];
                    let outcome = send_content_html_migrating(
                        &bot,
                        &state,
                        cid,
                        tid,
                        &html,
                        None,
                        Duration::from_secs(crate::bot::telegram::DAILY_SUMMARY_AUTO_CLEANUP_SECS),
                        &mut handled_chat_ids,
                    )
                    .await;
                    match outcome {
                        MigratingSendOutcome::Sent { effective_chat_id } => {
                            rare_chat_backoff.insert(effective_chat_id, now_inst + RARE_SENT_BACKOFF);
                            rare_chat_backoff.insert(cid, now_inst + RARE_SENT_BACKOFF);
                            match crate::db::achievements::mark_achievements_notified(
                                pool,
                                effective_chat_id,
                                &items,
                            )
                            .await
                            {
                                Err(err) => {
                                    warn!(
                                        chat_id = effective_chat_id,
                                        error = %err,
                                        "failed marking rare achievement notified; retrying once"
                                    );
                                    if let Err(err2) =
                                        crate::db::achievements::mark_achievements_notified(
                                            pool,
                                            effective_chat_id,
                                            &items,
                                        )
                                        .await
                                    {
                                        warn!(
                                            chat_id = effective_chat_id,
                                            error = %err2,
                                            "rare achievement mark_notified retry failed"
                                        );
                                    }
                                }
                                Ok(0) if effective_chat_id != cid => {
                                    let _ = crate::db::achievements::mark_achievements_notified(
                                        pool, cid, &items,
                                    )
                                    .await;
                                }
                                Ok(0) => {
                                    warn!(
                                        chat_id = effective_chat_id,
                                        "rare achievement mark_notified affected 0 rows"
                                    );
                                }
                                Ok(_) => {}
                            }
                        }
                        MigratingSendOutcome::Failed {
                            effective_chat_id, ..
                        } => {
                            rare_chat_backoff
                                .insert(effective_chat_id, now_inst + RARE_FAILED_BACKOFF);
                            rare_chat_backoff.insert(cid, now_inst + RARE_FAILED_BACKOFF);
                        }
                        MigratingSendOutcome::DuplicateSkipped => {}
                    }
                }
            }
        }
    });
}

/// Ставит недавно активные пары `(chat_id, user_id)` в очередь Контура A по keyset-курсору.
pub async fn enqueue_recently_active_achievements(state: &AppState, cursor: &mut (i64, i64)) {
    const PAGE_LIMIT: i64 = 250;
    match crate::db::achievements::list_recently_active_pairs(
        state.db.pool(),
        36,
        cursor.0,
        cursor.1,
        PAGE_LIMIT,
    )
    .await
    {
        Ok(pairs) => {
            for &(cid, uid) in &pairs {
                state.mark_achievement_dirty(cid, uid);
            }
            if pairs.len() as i64 == PAGE_LIMIT {
                *cursor = pairs[pairs.len() - 1];
            } else {
                *cursor = (i64::MIN, i64::MIN);
            }
        }
        Err(err) => warn!(error = %err, "failed listing recently active pairs for achievements"),
    }
}

#[cfg(feature = "daily")]
#[derive(FromRow)]
struct DueAutodrawChat {
    chat_id: i64,
    local_date: NaiveDate,
    pidor_due: bool,
    human_due: bool,
    pidor_pending: bool,
    human_pending: bool,
}

/// После `daily_autodraw_hour` начинает не более одной попытки авторозыгрыша на чат в день.
/// Если победитель записан, но еще не объявлен, повторяет объявление: истекший активный lease
/// подхватывается на следующем тике, а явно освобожденный после ошибки lease выдерживает
/// cooldown `AUTODRAW_RETRY_COOLDOWN_SECS` (10 минут); ручной /pidor или /human мгновенный.
#[cfg(feature = "daily")]
pub async fn run_daily_autodraw_tick(
    bot: &AppBot,
    state: &AppState,
    now: DateTime<Utc>,
) -> AppResult<usize> {
    use crate::features::daily_games::DailyGameKind;

    let due_chats = sqlx::query_as::<_, DueAutodrawChat>(
        r#"
        WITH valid_tz AS MATERIALIZED (
            SELECT name FROM pg_timezone_names
        ),
        localized AS (
            SELECT
                c.chat_id,
                c.daily_autodraw_hour,
                c.daily_autodraw_last_attempt,
                COALESCE(dgs.pidor_enabled, TRUE) AS pidor_enabled,
                COALESCE(dgs.human_enabled, TRUE) AS human_enabled,
                ($1::timestamptz AT TIME ZONE COALESCE(vt.name, 'Europe/Moscow')) AS local_ts
            FROM chats c
            LEFT JOIN daily_game_settings dgs ON dgs.chat_id = c.chat_id
            LEFT JOIN valid_tz vt ON vt.name = dgs.timezone
            WHERE c.chat_id < 0
              AND c.module_daily = TRUE
              AND c.daily_autodraw_enabled = TRUE
              AND c.bot_status NOT IN ('left', 'kicked')
        ),
        due AS (
            SELECT
                l.chat_id, l.local_ts::date AS local_date,
                GREATEST(p.reveal_lease_until, h.reveal_lease_until) AS last_reveal_attempt,
                (l.pidor_enabled AND p.chat_id IS NULL
                    AND l.daily_autodraw_last_attempt IS DISTINCT FROM l.local_ts::date) AS pidor_due,
                (l.human_enabled AND h.chat_id IS NULL
                    AND l.daily_autodraw_last_attempt IS DISTINCT FROM l.local_ts::date) AS human_due,
                (l.pidor_enabled AND p.revealed IS FALSE
                    AND (
                        p.reveal_lease_until IS NULL
                        OR (p.reveal_lease_token IS NOT NULL AND p.reveal_lease_until <= NOW())
                        OR (p.reveal_lease_token IS NULL
                            AND p.reveal_lease_until <= NOW() - make_interval(secs => $3))
                    )) AS pidor_pending,
                (l.human_enabled AND h.revealed IS FALSE
                    AND (
                        h.reveal_lease_until IS NULL
                        OR (h.reveal_lease_token IS NOT NULL AND h.reveal_lease_until <= NOW())
                        OR (h.reveal_lease_token IS NULL
                            AND h.reveal_lease_until <= NOW() - make_interval(secs => $3))
                    )) AS human_pending
            FROM localized l
            LEFT JOIN daily_game_rolls p ON p.chat_id = l.chat_id
                AND p.game_kind = 'pidor' AND p.roll_date = l.local_ts::date
            LEFT JOIN daily_game_rolls h ON h.chat_id = l.chat_id
                AND h.game_kind = 'human' AND h.roll_date = l.local_ts::date
            WHERE EXTRACT(HOUR FROM l.local_ts)::INT >= l.daily_autodraw_hour
        )
        SELECT chat_id, local_date, pidor_due, human_due, pidor_pending, human_pending
        FROM due
        WHERE pidor_due OR human_due OR pidor_pending OR human_pending
        -- A full batch of failed deliveries must not starve new games or later retries.
        ORDER BY (pidor_due OR human_due) DESC, last_reveal_attempt NULLS FIRST, chat_id
        LIMIT $2
        "#,
    )
    .bind(now)
    .bind(SCHEDULER_BATCH_LIMIT)
    .bind(AUTODRAW_RETRY_COOLDOWN_SECS)
    .fetch_all(state.db.pool())
    .await?;

    let mut sent = 0usize;
    for chat in due_chats {
        if state.shutdown.is_cancelled() {
            break;
        }
        // Recheck the live settings even for retries: earlier chats may have taken minutes.
        // Only new draws need the daily claim. Pending winners have their own reveal lease.
        let slot = if chat.human_due || chat.pidor_due {
            sqlx::query_scalar(
                r#"
                UPDATE chats
                SET daily_autodraw_last_attempt = $2
                WHERE chat_id = $1
                  AND module_daily AND daily_autodraw_enabled
                  AND bot_status NOT IN ('left', 'kicked')
                  AND daily_autodraw_last_attempt IS DISTINCT FROM $2
                RETURNING home_thread_id
                "#,
            )
            .bind(chat.chat_id)
            .bind(chat.local_date)
        } else {
            sqlx::query_scalar(
                "SELECT home_thread_id FROM chats
                 WHERE chat_id = $1 AND module_daily AND daily_autodraw_enabled
                   AND bot_status NOT IN ('left', 'kicked')",
            )
            .bind(chat.chat_id)
        };
        let live_home_thread = match slot.fetch_optional(state.db.pool()).await {
            Ok(Some(thread)) => thread,
            Ok(None) => continue,
            Err(err) => {
                warn!(chat_id = chat.chat_id, error = %err, "failed checking daily autodraw slot");
                continue;
            }
        };

        let cid = ChatId(chat.chat_id);
        let tid = home_thread(live_home_thread);
        for (due, kind) in [
            (chat.human_due || chat.human_pending, DailyGameKind::Human),
            (chat.pidor_due || chat.pidor_pending, DailyGameKind::Pidor),
        ] {
            if !due {
                continue;
            }
            match crate::bot::handlers::daily_games::run_scheduled_daily_roll_outcome(
                bot, state, cid, tid, kind, now,
            )
            .await
            {
                Ok(crate::bot::handlers::daily_games::ScheduledRollOutcome::Published) => {
                    sent += 1;
                    state
                        .metrics
                        .bot_autodraw_sent_total
                        .fetch_add(1, Ordering::Relaxed);
                }
                Ok(crate::bot::handlers::daily_games::ScheduledRollOutcome::TransientError) => {
                    warn!(
                        chat_id = chat.chat_id,
                        game_kind = kind.as_db(),
                        "scheduled daily autodraw deferred due to transient error"
                    );
                }
                Ok(_) => {}
                Err(err) => {
                    warn!(
                        chat_id = chat.chat_id,
                        game_kind = kind.as_db(),
                        error = %err,
                        "scheduled daily autodraw failed"
                    );
                }
            }
        }
    }
    Ok(sent)
}

#[derive(FromRow)]
struct DueDigestCandidate {
    chat_id: i64,
    iso_week: String,
    local_date: NaiveDate,
}

#[derive(FromRow)]
struct ClaimedDigestChat {
    title: String,
    home_thread_id: Option<i64>,
    module_stats: bool,
    module_reputation: bool,
    module_quotes: bool,
    module_daily: bool,
    module_challenges: bool,
    module_fun: bool,
    module_miniapp: bool,
}

/// Проверяет активные чаты с `weekly_digest_enabled = TRUE` по воскресеньям с 20:00
/// по локальному времени чата, перепроверяет живые флаги модулей при атомарном захвате недели,
/// пропускает тихие чаты (< 10 сообщений за 7 дней) и откатывает захват при транзиентном сбое.
pub async fn run_weekly_digest_tick(
    bot: &AppBot,
    state: &AppState,
    now: DateTime<Utc>,
) -> AppResult<usize> {
    let candidates = sqlx::query_as::<_, DueDigestCandidate>(
        r#"
        WITH valid_tz AS MATERIALIZED (
            SELECT name FROM pg_timezone_names
        ),
        localized AS (
            SELECT
                c.chat_id,
                c.weekly_digest_last_sent_week,
                ($1::timestamptz AT TIME ZONE COALESCE(vt.name, 'Europe/Moscow')) AS local_ts
            FROM chats c
            LEFT JOIN daily_game_settings dgs ON dgs.chat_id = c.chat_id
            LEFT JOIN valid_tz vt ON vt.name = dgs.timezone
            WHERE c.chat_id < 0
              AND c.weekly_digest_enabled = TRUE
              AND c.bot_status NOT IN ('left', 'kicked')
        )
        SELECT
            l.chat_id,
            to_char(l.local_ts, 'IYYY-"W"IW') AS iso_week,
            l.local_ts::date AS local_date
        FROM localized l
        WHERE EXTRACT(ISODOW FROM l.local_ts)::INT = 7
          AND EXTRACT(HOUR FROM l.local_ts)::INT >= 20
          AND COALESCE(l.weekly_digest_last_sent_week, '') <> to_char(l.local_ts, 'IYYY-"W"IW')
        ORDER BY l.chat_id
        LIMIT $2
        "#,
    )
    .bind(now)
    .bind(SCHEDULER_BATCH_LIMIT)
    .fetch_all(state.db.pool())
    .await?;

    let mut sent = 0usize;
    let since = now - chrono::Duration::days(7);
    let mut handled_chat_ids: HashSet<i64> = HashSet::new();

    for cand in candidates {
        if handled_chat_ids.contains(&cand.chat_id) {
            continue;
        }
        if state.shutdown.is_cancelled() {
            break;
        }
        // Атомарно резервируем неделю и читаем актуальные флаги модулей + home_thread_id.
        let claimed = match sqlx::query_as::<_, ClaimedDigestChat>(
            r#"
            UPDATE chats
            SET weekly_digest_last_sent_week = $2
            WHERE chat_id = $1
              AND weekly_digest_enabled = TRUE
              AND bot_status NOT IN ('left', 'kicked')
              AND COALESCE(weekly_digest_last_sent_week, '') <> $2
            RETURNING
                COALESCE(NULLIF(title, ''), 'Этот чат') AS title,
                home_thread_id,
                module_stats,
                module_reputation,
                module_quotes,
                module_daily,
                module_challenges,
                module_fun,
                module_miniapp
            "#,
        )
        .bind(cand.chat_id)
        .bind(&cand.iso_week)
        .fetch_optional(state.db.pool())
        .await
        {
            Ok(v) => v,
            Err(err) => {
                warn!(chat_id = cand.chat_id, error = %err, "failed claiming weekly digest slot");
                continue;
            }
        };
        let Some(chat) = claimed else {
            continue;
        };

        let weekly_msgs = match count_report_messages(
            state.db.pool(),
            cand.chat_id,
            since,
            now,
            chat.module_stats,
        )
        .await
        {
            Ok(n) => n,
            Err(err) => {
                warn!(chat_id = cand.chat_id, error = %err, "failed counting weekly messages");
                release_digest_claim(state.db.pool(), cand.chat_id, &cand.iso_week).await;
                continue;
            }
        };

        if weekly_msgs < MIN_WEEKLY_DIGEST_MESSAGES {
            debug!(
                chat_id = cand.chat_id,
                weekly_msgs,
                iso_week = %cand.iso_week,
                "skipping weekly digest for quiet chat"
            );
            continue;
        }

        let modules = ChatModules {
            stats: chat.module_stats,
            reputation: chat.module_reputation,
            quotes: chat.module_quotes,
            daily: chat.module_daily,
            challenges: chat.module_challenges,
            fun: chat.module_fun,
            miniapp: chat.module_miniapp,
        };
        let html = match build_weekly_digest_html(
            state.db.pool(),
            cand.chat_id,
            &chat.title,
            modules,
            weekly_msgs,
            since..now,
            cand.local_date,
        )
        .await
        {
            Ok(Some(h)) => h,
            Ok(None) => continue,
            Err(err) => {
                warn!(chat_id = cand.chat_id, error = %err, "failed building weekly digest HTML");
                release_digest_claim(state.db.pool(), cand.chat_id, &cand.iso_week).await;
                continue;
            }
        };

        let tid = home_thread(chat.home_thread_id);
        match send_content_html_migrating(
            bot,
            state,
            cand.chat_id,
            tid,
            &html,
            None,
            Duration::from_secs(crate::bot::telegram::CONTENT_AUTO_CLEANUP_SECS),
            &mut handled_chat_ids,
        )
        .await
        {
            MigratingSendOutcome::Sent { .. } => {
                sent += 1;
                state
                    .metrics
                    .bot_digest_sent_total
                    .fetch_add(1, Ordering::Relaxed);
            }
            MigratingSendOutcome::DuplicateSkipped => {}
            MigratingSendOutcome::Failed {
                err,
                effective_chat_id,
                migration_failed,
            } => {
                warn!(
                    chat_id = effective_chat_id,
                    iso_week = %cand.iso_week,
                    error = %err,
                    "failed sending weekly digest; releasing claim if transient"
                );
                // Откатываем claim только при временной ошибке (если бота кикнули, оставляем помеченным).
                if !matches!(
                    err,
                    crate::error::AppError::Telegram(teloxide::RequestError::Api(
                        teloxide::ApiError::BotKicked
                            | teloxide::ApiError::BotKickedFromSupergroup
                            | teloxide::ApiError::BotKickedFromChannel
                            | teloxide::ApiError::ChatNotFound
                            | teloxide::ApiError::GroupDeactivated
                    ))
                ) {
                    release_digest_claim(state.db.pool(), effective_chat_id, &cand.iso_week).await;
                    if migration_failed && effective_chat_id != cand.chat_id {
                        release_digest_claim(state.db.pool(), cand.chat_id, &cand.iso_week).await;
                    }
                }
            }
        }
    }

    Ok(sent)
}

async fn release_digest_claim(pool: &sqlx::PgPool, chat_id: i64, iso_week: &str) {
    let _ = sqlx::query(
        "UPDATE chats SET weekly_digest_last_sent_week = NULL WHERE chat_id = $1 AND weekly_digest_last_sent_week = $2",
    )
    .bind(chat_id)
    .bind(iso_week)
    .execute(pool)
    .await;
}

#[cfg(feature = "stats")]
#[derive(FromRow)]
struct DueMatQuizCandidate {
    chat_id: i64,
    home_thread_id: Option<i64>,
    iso_week: String,
}

/// Independent weekly Sunday (>= 20:00 local time) scheduler for the «Кто главный сапожник недели?»
/// quiz poll. Decoupled from `weekly_digest_enabled`, uses atomic claim-first SQL.
#[cfg(feature = "stats")]
pub async fn run_weekly_mat_quiz_tick(
    bot: &AppBot,
    state: &AppState,
    now: DateTime<Utc>,
) -> AppResult<usize> {
    let candidates: Vec<DueMatQuizCandidate> = sqlx::query_as(
        r#"
        WITH valid_tz AS MATERIALIZED (
            SELECT name FROM pg_timezone_names
        ),
        localized AS (
            SELECT
                c.chat_id,
                c.home_thread_id,
                c.mat_weekly_quiz_last_week,
                ($1::timestamptz AT TIME ZONE COALESCE(vt.name, 'Europe/Moscow')) AS local_ts
            FROM chats c
            LEFT JOIN daily_game_settings dgs ON dgs.chat_id = c.chat_id
            LEFT JOIN valid_tz vt ON vt.name = dgs.timezone
            WHERE c.chat_id < 0
              AND c.mat_weekly_quiz_enabled = TRUE
              AND c.module_stats = TRUE
              AND c.bot_status NOT IN ('left', 'kicked')
        )
        SELECT
            l.chat_id,
            l.home_thread_id,
            to_char(l.local_ts, 'IYYY-"W"IW') AS iso_week
        FROM localized l
        WHERE EXTRACT(ISODOW FROM l.local_ts)::INT = 7
          AND EXTRACT(HOUR FROM l.local_ts)::INT >= 20
          AND l.mat_weekly_quiz_last_week IS DISTINCT FROM to_char(l.local_ts, 'IYYY-"W"IW')
        ORDER BY l.chat_id
        LIMIT $2
        "#,
    )
    .bind(now)
    .bind(SCHEDULER_BATCH_LIMIT)
    .fetch_all(state.db.pool())
    .await?;

    let mut sent = 0_usize;
    let mut handled_chat_ids: HashSet<i64> = HashSet::new();
    for cand in candidates {
        if state.shutdown.is_cancelled() {
            break;
        }
        if handled_chat_ids.contains(&cand.chat_id) {
            continue;
        }
        if !crate::db::profanity::claim_weekly_mat_quiz(
            state.db.pool(),
            cand.chat_id,
            &cand.iso_week,
        )
        .await?
        {
            continue;
        }
        let tid = home_thread(cand.home_thread_id);
        match crate::bot::mat::send_weekly_mat_quiz(bot, state, ChatId(cand.chat_id), tid).await {
            Ok(true) => {
                handled_chat_ids.insert(cand.chat_id);
                sent += 1;
            }
            Ok(false) => {
                handled_chat_ids.insert(cand.chat_id);
            }
            Err(crate::error::AppError::Telegram(teloxide::RequestError::MigrateToChatId(
                new_id,
            ))) => {
                warn!(
                    old_chat_id = cand.chat_id,
                    new_chat_id = new_id.0,
                    "chat upgraded to supergroup during weekly mat quiz; migrating"
                );
                let migration_ok = match crate::bot::handlers::handle_chat_migration(
                    state,
                    cand.chat_id,
                    new_id.0,
                )
                .await
                {
                    Ok(_) => true,
                    Err(err) => {
                        warn!(
                            old_chat_id = cand.chat_id,
                            new_chat_id = new_id.0,
                            error = %err,
                            "handle_chat_migration failed during weekly mat quiz"
                        );
                        false
                    }
                };
                let duplicate = handled_chat_ids.contains(&new_id.0);
                handled_chat_ids.insert(cand.chat_id);
                handled_chat_ids.insert(new_id.0);
                if duplicate {
                    continue;
                }
                match crate::bot::mat::send_weekly_mat_quiz(bot, state, new_id, None).await {
                    Ok(true) => sent += 1,
                    Ok(false) => {}
                    Err(retry_err) => {
                        warn!(
                            chat_id = new_id.0,
                            error = %retry_err,
                            "weekly mat quiz retry after migration failed"
                        );
                        if !matches!(
                            retry_err,
                            crate::error::AppError::Telegram(teloxide::RequestError::Api(_))
                        ) {
                            let release_id = if migration_ok { new_id.0 } else { cand.chat_id };
                            crate::db::profanity::release_weekly_mat_quiz_claim(
                                state.db.pool(),
                                release_id,
                                &cand.iso_week,
                            )
                            .await;
                        }
                    }
                }
            }
            Err(err) => {
                warn!(chat_id = cand.chat_id, error = %err, "weekly mat quiz send failed");
                if !matches!(
                    err,
                    crate::error::AppError::Telegram(teloxide::RequestError::Api(_))
                ) {
                    crate::db::profanity::release_weekly_mat_quiz_claim(
                        state.db.pool(),
                        cand.chat_id,
                        &cand.iso_week,
                    )
                    .await;
                }
            }
        }
    }
    Ok(sent)
}

#[derive(FromRow)]
struct DueDailySummaryCandidate {
    chat_id: i64,
    local_date: NaiveDate,
    cutoff_utc: DateTime<Utc>,
    tz_offset_secs: i32,
}

#[derive(Debug, Default)]
pub struct SummaryBatchBreaker {
    consecutive_primary_failures: AtomicUsize,
    tripped: AtomicBool,
}

impl SummaryBatchBreaker {
    const TRIP_THRESHOLD: usize = 2;

    pub fn is_open(&self) -> bool {
        self.tripped.load(Ordering::Acquire)
    }

    pub fn record_primary_outcome(&self, primary_succeeded: bool, error_class: Option<&str>) {
        if primary_succeeded {
            self.consecutive_primary_failures
                .store(0, Ordering::Release);
            return;
        }
        if !matches!(
            error_class,
            Some(
                "http_401"
                    | "http_402"
                    | "http_403"
                    | "http_404"
                    | "http_429"
                    | "http_5xx"
                    | "timeout"
                    | "network"
                    | "oauth_relogin"
            )
        ) {
            // Non-upstream failure (e.g. invalid_json/ungrounded) means primary answered.
            self.consecutive_primary_failures
                .store(0, Ordering::Release);
            return;
        }
        let streak = self
            .consecutive_primary_failures
            .fetch_add(1, Ordering::AcqRel)
            + 1;
        if streak >= Self::TRIP_THRESHOLD && !self.tripped.swap(true, Ordering::AcqRel) {
            warn!(
                event = "llm_primary_circuit_open",
                error_class = error_class.unwrap_or("unknown"),
                "tripping summary primary circuit breaker for remainder of batch"
            );
        }
    }
}

fn snapshot_origin_for(status: &str, provider: &str) -> &'static str {
    if provider == "local" {
        return "template";
    }
    match status {
        "ok" => "llm",
        "fallback_zai" => "fallback",
        _ => "template",
    }
}

#[cfg(feature = "stats")]
fn format_daily_profanity_highlight(
    hl: &crate::db::profanity::DailyProfanityHighlight,
) -> Option<String> {
    if let Some((top_name, swears, pct)) = &hl.top_swearer {
        let pct_ru = format!("{pct:.1}").replace('.', ",");
        let top_clean = top_name.replace('@', "＠");
        let safe_top = escape_html(&top_clean);
        let clean_part = hl
            .cleanest
            .as_ref()
            .map(|(n, _)| {
                let clean = n.replace('@', "＠");
                format!(" · 😇 Святой дня · <b>{}</b>", escape_html(&clean))
            })
            .unwrap_or_default();
        let mat_word = crate::db::profanity::plural_mat(*swears);
        Some(format!(
            "🤬 Сапожник дня · <b>{safe_top}</b> ({swears} {mat_word}, {pct_ru}%){clean_part}"
        ))
    } else if hl.total_swears == 0 {
        Some("🧼 Чистый день · ни одного мата в чате".to_owned())
    } else {
        None
    }
}

fn is_stage1_all_budget_blocked(
    summary_cfg: &crate::config::SummaryConfig,
    ai_cost: &crate::db::llm_cost::LlmCostTracker,
    utc_today: NaiveDate,
) -> bool {
    let provider_for = |m: &str| {
        summary_cfg
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .filter(|_| !summary_cfg.api_key.trim().is_empty())
            .map(|u| crate::features::ai_summary::infer_summary_provider(u, m))
            .unwrap_or("openai")
    };
    let primary_blocked = ai_cost.is_budget_exceeded_for(
        utc_today,
        provider_for(summary_cfg.model.as_str()),
        summary_cfg.model.as_str(),
    );
    if !primary_blocked {
        return false;
    }
    match summary_cfg
        .busy_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(busy_model) => {
            ai_cost.is_budget_exceeded_for(utc_today, provider_for(busy_model), busy_model)
        }
        None => true,
    }
}

fn alert_summary_failures(status: &str, raw_primary_class: Option<&str>) {
    let Some(gt) = crate::observability::glitchtip::global() else {
        return;
    };
    if status == "failed" {
        gt.capture_error(
            "summary:failed",
            "error",
            "daily summary exhausted across all providers",
            &[("feature", "summary"), ("status", "failed")],
            true,
        );
    }
    if let Some(class @ ("http_401" | "http_402" | "http_403" | "oauth_relogin")) =
        raw_primary_class
    {
        gt.capture_error(
            &format!("summary:primary:{class}"),
            "error",
            &format!("daily summary primary auth/billing error ({class})"),
            &[("feature", "summary"), ("error_class", class)],
            true,
        );
    }
}

struct PreparedSummary {
    cand: DueDailySummaryCandidate,
    chat: ClaimedDailySummaryChat,
    html: String,
    summary_ach_items: Vec<(i64, String, i16)>,
    snapshot_origin: &'static str,
    llm_called: bool,
}

#[derive(FromRow)]
struct ClaimedDailySummaryChat {
    title: String,
    home_thread_id: Option<i64>,
    archive_texts: bool,
    module_stats: bool,
    module_reputation: bool,
    module_quotes: bool,
    module_daily: bool,
    module_challenges: bool,
    module_fun: bool,
    module_miniapp: bool,
    daily_summary_remarks_enabled: bool,
    prev_sent_date: Option<NaiveDate>,
    prev_cutoff_at: Option<DateTime<Utc>>,
}

async fn run_openai_oauth_health_tick(bot: &AppBot, state: &AppState, relogin_alerted: &mut bool) {
    let Some(store) = state.openai_oauth.as_deref() else {
        return;
    };
    let health = store.check_and_refresh_if_needed(7200).await;
    state
        .metrics
        .set_ai_oauth_status(health.ok, health.expires_in_secs);
    if health.ok {
        *relogin_alerted = false;
    } else if health.needs_relogin && !*relogin_alerted {
        *relogin_alerted = true;
        if let Some(owner_id) = state.cfg.telegram.owner_user_id {
            let msg = "⚠️ OpenAI OAuth для ИИ-саммари дня требует повторного входа (<code>invalid_grant</code>). До обновления токена OpenAI отключен.";
            let _ = send_content_html(bot, state, ChatId(owner_id), None, None, msg).await;
        }
    }
}

/// Проверяет активные чаты с `daily_summary_enabled = TRUE` и локальным временем >= 21:55
/// по часовому поясу чата, атомарно бронирует дату саммари, пропускает тихие чаты
/// (< MIN_DAILY_SUMMARY_MESSAGES сообщений за день) и откатывает бронь при транзиентном сбое.
pub async fn run_daily_summary_tick(
    bot: &AppBot,
    state: &AppState,
    now: DateTime<Utc>,
) -> AppResult<usize> {
    run_daily_summary_tick_for_chat(bot, state, now, None).await
}

pub async fn run_daily_summary_tick_for_chat(
    bot: &AppBot,
    state: &AppState,
    now: DateTime<Utc>,
    only_chat_id: Option<i64>,
) -> AppResult<usize> {
    let mut candidates = sqlx::query_as::<_, DueDailySummaryCandidate>(
        r#"
        WITH valid_tz AS MATERIALIZED (
            SELECT name FROM pg_timezone_names
        ),
        localized AS (
            SELECT
                c.chat_id,
                c.daily_summary_last_sent_date,
                COALESCE(vt.name, 'Europe/Moscow') AS tz_name,
                ($1::timestamptz AT TIME ZONE COALESCE(vt.name, 'Europe/Moscow')) AS local_ts
            FROM chats c
            LEFT JOIN daily_game_settings dgs ON dgs.chat_id = c.chat_id
            LEFT JOIN valid_tz vt ON vt.name = dgs.timezone
            WHERE c.chat_id < 0
              AND c.daily_summary_enabled = TRUE
              AND c.bot_status NOT IN ('left', 'kicked')
        ),
        cutoffs AS (
            SELECT
                l.*,
                (((l.local_ts::date)::timestamp + INTERVAL '21 hours 55 minutes')
                    AT TIME ZONE l.tz_name) AS cutoff_utc
            FROM localized l
        )
        SELECT
            c.chat_id,
            c.local_ts::date AS local_date,
            c.cutoff_utc,
            EXTRACT(EPOCH FROM ((c.cutoff_utc AT TIME ZONE c.tz_name) - (c.cutoff_utc AT TIME ZONE 'UTC')))::INT AS tz_offset_secs
        FROM cutoffs c
        WHERE (
                EXTRACT(HOUR FROM c.local_ts)::INT > 21
                OR (
                    EXTRACT(HOUR FROM c.local_ts)::INT = 21
                    AND EXTRACT(MINUTE FROM c.local_ts)::INT >= 55
                )
              )
          AND (
                c.daily_summary_last_sent_date IS NULL
                OR c.daily_summary_last_sent_date < c.local_ts::date
              )
        ORDER BY c.chat_id
        LIMIT $2
        "#,
    )
    .bind(now)
    .bind(SCHEDULER_BATCH_LIMIT)
    .fetch_all(state.db.pool())
    .await?;
    if let Some(target_cid) = only_chat_id {
        candidates.retain(|c| c.chat_id == target_cid);
    }

    let breaker = Arc::new(SummaryBatchBreaker::default());
    let mut sent = 0usize;
    let mut handled_chat_ids: HashSet<i64> = HashSet::new();
    let mut queue = candidates.into_iter();

    for cand in queue.by_ref() {
        if state.shutdown.is_cancelled() {
            break;
        }
        if handled_chat_ids.contains(&cand.chat_id) {
            continue;
        }
        let Some(prepared) = prepare_daily_summary(state, &breaker, cand, now).await else {
            continue;
        };
        let warmed = prepared.llm_called;
        deliver_daily_summary(bot, state, prepared, &mut handled_chat_ids, &mut sent).await;
        if warmed {
            break;
        }
    }

    let rest: Vec<_> = queue
        .filter(|c| !handled_chat_ids.contains(&c.chat_id))
        .collect();
    if !rest.is_empty() && !state.shutdown.is_cancelled() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        let breaker_ref: &SummaryBatchBreaker = &breaker;
        let produce = async move {
            stream::iter(rest)
                .map(|cand| prepare_daily_summary(state, breaker_ref, cand, now))
                .buffer_unordered(2)
                .for_each(|prepared| {
                    let tx = tx.clone();
                    async move {
                        if let Some(prepared) = prepared {
                            let _ = tx.send(prepared).await;
                        }
                    }
                })
                .await;
        };
        let consume = async {
            while let Some(prepared) = rx.recv().await {
                deliver_daily_summary(bot, state, prepared, &mut handled_chat_ids, &mut sent).await;
            }
        };
        tokio::join!(produce, consume);
    }

    Ok(sent)
}

async fn prepare_daily_summary(
    state: &AppState,
    breaker: &SummaryBatchBreaker,
    cand: DueDailySummaryCandidate,
    now: DateTime<Utc>,
) -> Option<PreparedSummary> {
    if state.shutdown.is_cancelled() {
        return None;
    }
    let mut snapshot_origin: &'static str = "template";
    let mut llm_called = false;
    // Атомарно бронируем дату и курсор окна 21:55 -> 21:55, сохраняя прошлые значения для отката.
    let claimed = match sqlx::query_as::<_, ClaimedDailySummaryChat>(
        r#"
            WITH prev AS (
                SELECT chat_id, daily_summary_last_sent_date, daily_summary_last_cutoff_at
                FROM chats
                WHERE chat_id = $1
                  AND daily_summary_enabled = TRUE
                  AND bot_status NOT IN ('left', 'kicked')
                  AND (daily_summary_last_sent_date IS NULL OR daily_summary_last_sent_date < $2)
                FOR UPDATE
            )
            UPDATE chats AS c
            SET daily_summary_last_sent_date = $2,
                daily_summary_last_cutoff_at = $3
            FROM prev
            WHERE c.chat_id = prev.chat_id
            RETURNING
                COALESCE(NULLIF(c.title, ''), 'Этот чат') AS title,
                c.home_thread_id,
                c.archive_texts,
                c.module_stats,
                c.module_reputation,
                c.module_quotes,
                c.module_daily,
                c.module_challenges,
                c.module_fun,
                c.module_miniapp,
                c.daily_summary_remarks_enabled,
                prev.daily_summary_last_sent_date AS prev_sent_date,
                prev.daily_summary_last_cutoff_at AS prev_cutoff_at
            "#,
    )
    .bind(cand.chat_id)
    .bind(cand.local_date)
    .bind(cand.cutoff_utc)
    .fetch_optional(state.db.pool())
    .await
    {
        Ok(v) => v,
        Err(err) => {
            warn!(chat_id = cand.chat_id, error = %err, "failed claiming daily summary slot");
            return None;
        }
    };
    let chat = claimed?;

    let window_end_utc = cand.cutoff_utc;
    let floor_48h = window_end_utc - chrono::Duration::hours(48);
    let default_24h = window_end_utc - chrono::Duration::hours(24);
    let window_start_utc = match chat.prev_cutoff_at {
        Some(prev) if prev < window_end_utc => {
            let prev_cutoff_local_date =
                (prev + chrono::Duration::seconds(i64::from(cand.tz_offset_secs))).date_naive();
            if chat
                .prev_sent_date
                .is_some_and(|sent| sent > prev_cutoff_local_date)
            {
                default_24h
            } else {
                prev.max(floor_48h)
            }
        }
        _ => default_24h,
    };

    let daily_msgs = match count_report_messages(
        state.db.pool(),
        cand.chat_id,
        window_start_utc,
        window_end_utc,
        chat.module_stats,
    )
    .await
    {
        Ok(n) => n,
        Err(err) => {
            warn!(chat_id = cand.chat_id, error = %err, "failed counting daily messages");
            release_daily_summary_claim(
                state.db.pool(),
                cand.chat_id,
                cand.local_date,
                chat.prev_sent_date,
                chat.prev_cutoff_at,
            )
            .await;
            return None;
        }
    };

    if daily_msgs < MIN_DAILY_SUMMARY_MESSAGES {
        debug!(
            chat_id = cand.chat_id,
            daily_msgs,
            local_date = %cand.local_date,
            "skipping daily summary for quiet chat"
        );
        return None;
    }

    let modules = ChatModules {
        stats: chat.module_stats,
        reputation: chat.module_reputation,
        quotes: chat.module_quotes,
        daily: chat.module_daily,
        challenges: chat.module_challenges,
        fun: chat.module_fun,
        miniapp: chat.module_miniapp,
    };
    let profanity_highlight: Option<String> = {
        #[cfg(feature = "stats")]
        {
            if chat.module_stats
                && let Ok(Some(hl)) = crate::db::profanity::get_chat_daily_profanity_highlights(
                    state.db.pool(),
                    cand.chat_id,
                    now.date_naive(),
                )
                .await
            {
                format_daily_profanity_highlight(&hl)
            } else {
                None
            }
        }
        #[cfg(not(feature = "stats"))]
        {
            None
        }
    };

    let (summary_ach_items, achievements_section): (Vec<(i64, String, i16)>, Option<String>) =
        match crate::db::achievements::list_pending_summary_announcements(
            state.db.pool(),
            cand.chat_id,
        )
        .await
        {
            Ok(mut pending) => {
                pending.retain(|a| a.rarity.is_summary_eligible());
                pending.sort_by_key(|a| std::cmp::Reverse(a.rarity));
                pending.truncate(crate::features::achievements::MAX_SUMMARY_ITEMS);
                let section = crate::features::achievements::render_summary_block(&pending);
                let ids = pending
                    .into_iter()
                    .map(|a| (a.user_id, a.achievement_id, a.level))
                    .collect();
                (ids, section)
            }
            Err(err) => {
                warn!(chat_id = cand.chat_id, error = %err, "failed loading pending summary achievements");
                (Vec::new(), None)
            }
        };

    let ai_section = if state.cfg.summary.enabled && chat.archive_texts {
        let utc_today = now.date_naive();
        let stage1_budget_blocked =
            is_stage1_all_budget_blocked(&state.cfg.summary, &state.ai_cost, utc_today);
        let fallback_allowed_and_unblocked = state.cfg.summary.allow_fallback_provider
            && !state.cfg.llm.api_key.trim().is_empty()
            && !state.ai_cost.is_budget_exceeded_for(
                utc_today,
                crate::features::ai_summary::infer_summary_provider(
                    state.cfg.llm.base_url.trim(),
                    &state.cfg.summary.fallback_model,
                ),
                &state.cfg.summary.fallback_model,
            );
        if stage1_budget_blocked && !fallback_allowed_and_unblocked {
            if daily_msgs >= state.cfg.summary.min_messages as i64 {
                let _ = crate::db::llm_cost::record_quota_denial(
                    state.db.pool(),
                    utc_today,
                    crate::db::llm_cost::QUOTA_SCOPE_GLOBAL,
                    0,
                    "summary",
                )
                .await;
                state.metrics.record_summary_run_status(2);
                state.metrics.record_ai_feature_run(
                    crate::observability::AiFeature::Summary,
                    crate::observability::AiFeatureOutcome::Quota,
                );
            }
            None
        } else {
            #[cfg(feature = "fun")]
            let fallback_http = &state.llm_http;
            #[cfg(not(feature = "fun"))]
            let fallback_http = &reqwest::Client::new();
            // Pass full summary config so Stage 1 routes once after building the transcript.
            let mut effective_summary_cfg = state.cfg.summary.clone();
            effective_summary_cfg.allow_fallback_provider = fallback_allowed_and_unblocked;
            let oauth_opt = if stage1_budget_blocked {
                effective_summary_cfg.base_url = None;
                effective_summary_cfg.api_key.clear();
                None
            } else {
                state.openai_oauth.as_deref()
            };
            // Двухфазный бюджет UTF-16: сначала меряем не-AI часть сводки,
            // затем выдаем AI-блоку точный лимит (общий хелпер с тихой регенерацией).
            let non_ai_res = build_daily_summary_html(
                state.db.pool(),
                cand.chat_id,
                &chat.title,
                modules,
                daily_msgs,
                window_start_utc,
                window_end_utc,
                cand.local_date,
                None,
                profanity_highlight.as_deref(),
                achievements_section.as_deref(),
            )
            .await;
            if let Some(max_ai_utf16) = compute_ai_section_utf16_budget(
                &non_ai_res,
                chat.daily_summary_remarks_enabled,
                cand.chat_id,
            ) {
                let skip_primary = breaker.is_open() && fallback_allowed_and_unblocked;
                let ai_res = crate::features::ai_summary::generate_daily_ai_summary(
                    state.db.pool(),
                    fallback_http,
                    oauth_opt,
                    &effective_summary_cfg,
                    &state.cfg.llm,
                    cand.chat_id,
                    cand.local_date,
                    window_start_utc,
                    window_end_utc,
                    cand.tz_offset_secs,
                    Some(&state.ai_cost),
                    chat.daily_summary_remarks_enabled,
                    max_ai_utf16,
                    SummaryRunOptions {
                        origin: "scheduler",
                        skip_primary,
                    },
                )
                .await;
                llm_called = !ai_res.attempts.is_empty();
                snapshot_origin = snapshot_origin_for(ai_res.status, ai_res.provider);
                if !skip_primary
                    && !stage1_budget_blocked
                    && ai_res.error_class.as_deref() != Some("budget")
                    && ai_res.status != "quota_exceeded"
                    && ai_res.messages_considered >= state.cfg.summary.min_messages as i32
                {
                    let primary_ok = ai_res.status == "ok";
                    breaker.record_primary_outcome(primary_ok, ai_res.primary_error_class);
                    if let Some(raw_class) = ai_res.primary_error_class {
                        state
                            .metrics
                            .record_ai_primary_error_str(map_primary_error_class(raw_class));
                    }
                }
                alert_summary_failures(ai_res.status, ai_res.primary_error_class);
                for att in &ai_res.attempts {
                    let prov_metric = match att.provider {
                        "openai" => crate::observability::AiProvider::OpenAi,
                        "zai" => crate::observability::AiProvider::Zai,
                        "gemini" => crate::observability::AiProvider::Gemini,
                        _ => crate::observability::AiProvider::Custom,
                    };
                    let res_metric = match att.outcome {
                        "ok" => crate::observability::AiResult::Ok,
                        "ratelimit" => crate::observability::AiResult::Ratelimit,
                        "timeout" => crate::observability::AiResult::Timeout,
                        _ => crate::observability::AiResult::Error,
                    };
                    state.metrics.record_ai_request(prov_metric, res_metric);
                    state
                        .metrics
                        .record_ai_request_duration_ms(prov_metric, att.latency_ms.max(0) as u64);
                    state.metrics.record_ai_tokens(
                        prov_metric,
                        att.tokens_in.max(0) as u64,
                        att.tokens_out.max(0) as u64,
                    );
                    // record_llm_call теперь внутри generate_daily_ai_summary; здесь оставлены только метрики Prometheus.
                }
                if !ai_res.attempts.is_empty() {
                    state.metrics.record_handler_op_ms(
                        crate::observability::HandlerOp::Summary,
                        ai_res.latency_ms.max(0) as u64,
                    );
                }
                if ai_res.messages_considered >= state.cfg.summary.min_messages as i32 {
                    let (status_code, feat_outcome) = match ai_res.status {
                        "ok" => (0, crate::observability::AiFeatureOutcome::Ok),
                        "fallback_zai" => (1, crate::observability::AiFeatureOutcome::Fallback),
                        "quota_exceeded" => (2, crate::observability::AiFeatureOutcome::Quota),
                        "fallback_local" => (2, crate::observability::AiFeatureOutcome::Fallback),
                        _ => (3, crate::observability::AiFeatureOutcome::Error),
                    };
                    state.metrics.record_summary_run_status(status_code);
                    state.metrics.record_ai_feature_run(
                        crate::observability::AiFeature::Summary,
                        feat_outcome,
                    );
                }
                ai_res.html_section
            } else {
                None
            }
        }
    } else {
        None
    };

    let html = match build_daily_summary_html(
        state.db.pool(),
        cand.chat_id,
        &chat.title,
        modules,
        daily_msgs,
        window_start_utc,
        window_end_utc,
        cand.local_date,
        ai_section.as_deref(),
        profanity_highlight.as_deref(),
        achievements_section.as_deref(),
    )
    .await
    {
        Ok(Some(h)) => h,
        Ok(None) => return None,
        Err(err) => {
            warn!(chat_id = cand.chat_id, error = %err, "failed building daily summary HTML");
            release_daily_summary_claim(
                state.db.pool(),
                cand.chat_id,
                cand.local_date,
                chat.prev_sent_date,
                chat.prev_cutoff_at,
            )
            .await;
            return None;
        }
    };

    Some(PreparedSummary {
        cand,
        chat,
        html,
        summary_ach_items,
        snapshot_origin,
        llm_called,
    })
}

async fn deliver_daily_summary(
    bot: &AppBot,
    state: &AppState,
    prepared: PreparedSummary,
    handled_chat_ids: &mut HashSet<i64>,
    sent: &mut usize,
) {
    let PreparedSummary {
        cand,
        chat,
        html,
        summary_ach_items,
        snapshot_origin,
        ..
    } = prepared;
    if handled_chat_ids.contains(&cand.chat_id) {
        return;
    }
    let tid = home_thread(chat.home_thread_id);
    let summary_markup = daily_badge_summary_markup(state, cand.chat_id, cand.local_date).await;
    match send_content_html_migrating(
        bot,
        state,
        cand.chat_id,
        tid,
        &html,
        summary_markup,
        Duration::from_secs(crate::bot::telegram::DAILY_SUMMARY_AUTO_CLEANUP_SECS),
        handled_chat_ids,
    )
    .await
    {
        MigratingSendOutcome::Sent { effective_chat_id } => {
            if !summary_ach_items.is_empty()
                && let Err(err) = crate::db::achievements::mark_achievements_notified(
                    state.db.pool(),
                    effective_chat_id,
                    &summary_ach_items,
                )
                .await
            {
                warn!(
                    chat_id = effective_chat_id,
                    local_date = %cand.local_date,
                    error = %err,
                    "failed marking summary achievements notified"
                );
            }
            if let Err(err) = crate::features::ai_summary::save_daily_summary_with_origin(
                state.db.pool(),
                effective_chat_id,
                cand.local_date,
                &html,
                snapshot_origin,
            )
            .await
            {
                warn!(
                    chat_id = effective_chat_id,
                    local_date = %cand.local_date,
                    error = %err,
                    "failed saving daily summary snapshot"
                );
            }
            *sent += 1;
            state.metrics.record_daily_summary_sent();
            state
                .metrics
                .bot_digest_sent_total
                .fetch_add(1, Ordering::Relaxed);
            crate::features::ai_summary::record_feature_event_bg(
                state.db.pool().clone(),
                effective_chat_id,
                "daily_summary",
                "scheduler",
                true,
            );
        }
        MigratingSendOutcome::DuplicateSkipped => {}
        MigratingSendOutcome::Failed {
            err,
            effective_chat_id,
            migration_failed,
        } => {
            crate::features::ai_summary::record_feature_event_bg(
                state.db.pool().clone(),
                effective_chat_id,
                "daily_summary",
                "scheduler",
                false,
            );
            warn!(
                chat_id = effective_chat_id,
                local_date = %cand.local_date,
                error = %err,
                "failed sending daily summary; releasing claim if transient"
            );
            let is_permanent_api_error = matches!(
                err,
                crate::error::AppError::Telegram(teloxide::RequestError::Api(
                    teloxide::ApiError::BotKicked
                        | teloxide::ApiError::BotKickedFromSupergroup
                        | teloxide::ApiError::BotKickedFromChannel
                        | teloxide::ApiError::BotBlocked
                        | teloxide::ApiError::ChatNotFound
                        | teloxide::ApiError::GroupDeactivated
                        | teloxide::ApiError::UserDeactivated
                        | teloxide::ApiError::Unknown(_)
                ))
            );
            if !is_permanent_api_error {
                release_daily_summary_claim(
                    state.db.pool(),
                    effective_chat_id,
                    cand.local_date,
                    chat.prev_sent_date,
                    chat.prev_cutoff_at,
                )
                .await;
                if migration_failed && effective_chat_id != cand.chat_id {
                    release_daily_summary_claim(
                        state.db.pool(),
                        cand.chat_id,
                        cand.local_date,
                        chat.prev_sent_date,
                        chat.prev_cutoff_at,
                    )
                    .await;
                }
            }
        }
    }
}

async fn release_daily_summary_claim(
    pool: &sqlx::PgPool,
    chat_id: i64,
    local_date: NaiveDate,
    prev_sent_date: Option<NaiveDate>,
    prev_cutoff_at: Option<DateTime<Utc>>,
) {
    if let Err(err) = sqlx::query(
        "UPDATE chats SET daily_summary_last_sent_date = $3, daily_summary_last_cutoff_at = $4 WHERE chat_id = $1 AND daily_summary_last_sent_date = $2",
    )
    .bind(chat_id)
    .bind(local_date)
    .bind(prev_sent_date)
    .bind(prev_cutoff_at)
    .execute(pool)
    .await
    {
        warn!(chat_id, %local_date, error = %err, "failed releasing daily summary claim");
    }
}

/// Structured per-chat outcome returned by [`regenerate_daily_summaries_silent`].
#[derive(Debug, serde::Serialize)]
pub struct RegeneratedSummaryReport {
    pub chat_id: i64,
    pub summary_date: NaiveDate,
    pub daily_msgs: i64,
    pub provider: &'static str,
    pub model: String,
    pub status: &'static str,
    pub tokens_in: i32,
    pub tokens_out: i32,
    pub latency_ms: i32,
    pub html_chars: usize,
    pub saved: bool,
    pub error_class: Option<String>,
}

#[derive(FromRow)]
struct SilentRegenChatRow {
    chat_id: i64,
    title: String,
    archive_texts: bool,
    module_stats: bool,
    module_reputation: bool,
    module_quotes: bool,
    module_daily: bool,
    module_challenges: bool,
    module_fun: bool,
    module_miniapp: bool,
    daily_summary_remarks_enabled: bool,
    day_start_utc: DateTime<Utc>,
    day_end_utc: DateTime<Utc>,
    tz_offset_secs: i32,
}

/// Двухфазный бюджет UTF-16 для AI-секции суточной сводки: остаток от лимита
/// Telegram (3980 из 4096 UTF-16 единиц) за вычетом не-AI секций и служебного
/// запаса, ограниченный cap-ом формата сводки. Возвращает `None`, если остаток
/// меньше `MIN_AI_SECTION_UTF16`, тогда AI-блок пропускается.
fn compute_ai_section_utf16_budget(
    non_ai_res: &crate::error::AppResult<Option<String>>,
    remarks_enabled: bool,
    chat_id: i64,
) -> Option<usize> {
    const MIN_AI_SECTION_UTF16: usize = 600;
    let ai_cap = if remarks_enabled {
        crate::features::ai_summary::MAX_SUMMARY_REMARKS_RENDERED_UTF16
    } else {
        crate::features::ai_summary::MAX_SUMMARY_RENDERED_UTF16
    };
    match non_ai_res {
        Ok(Some(html)) => {
            let rem = 3980usize
                .saturating_sub(crate::features::ai_summary::estimate_telegram_utf16_len(html) + 4)
                .min(ai_cap);
            if rem < MIN_AI_SECTION_UTF16 {
                warn!(
                    chat_id,
                    rem,
                    "daily summary non-AI sections leave <{MIN_AI_SECTION_UTF16} UTF-16 units; skipping AI block"
                );
                None
            } else {
                Some(rem)
            }
        }
        Ok(None) => Some(ai_cap),
        Err(err) => {
            warn!(
                chat_id,
                error = %err,
                "daily summary non-AI sections build failed; using conservative AI budget"
            );
            Some(1800usize.min(ai_cap))
        }
    }
}

/// Silently regenerates daily summaries for `target_date` and upserts them into
/// `chat_daily_summaries` without sending any Telegram messages or altering
/// `chats.daily_summary_last_sent_date`. Historical backfill intentionally uses
/// calendar-day bounds `[00:00, 24:00)` in the chat timezone rather than the
/// live rolling `21:55 -> 21:55` cursor.
#[allow(clippy::too_many_arguments)]
pub async fn regenerate_daily_summaries_silent(
    pool: &sqlx::PgPool,
    llm_http: &reqwest::Client,
    openai_oauth: Option<&crate::features::ai_summary::OpenAiOAuthStore>,
    ai_cost: &crate::db::llm_cost::LlmCostTracker,
    cfg: &crate::config::AppConfig,
    target_date: NaiveDate,
    only_chat_id: Option<i64>,
) -> AppResult<Vec<RegeneratedSummaryReport>> {
    let rows = sqlx::query_as::<_, SilentRegenChatRow>(
        r#"
        WITH valid_tz AS MATERIALIZED (
            SELECT name FROM pg_timezone_names
        ),
        scoped AS (
            SELECT
                c.chat_id,
                COALESCE(NULLIF(c.title, ''), 'Этот чат') AS title,
                c.archive_texts,
                c.module_stats,
                c.module_reputation,
                c.module_quotes,
                c.module_daily,
                c.module_challenges,
                c.module_fun,
                c.module_miniapp,
                c.daily_summary_remarks_enabled,
                COALESCE(vt.name, 'Europe/Moscow') AS tz_name
            FROM chats c
            LEFT JOIN daily_game_settings dgs ON dgs.chat_id = c.chat_id
            LEFT JOIN valid_tz vt ON vt.name = dgs.timezone
            WHERE c.chat_id < 0
              AND c.daily_summary_enabled = TRUE
              AND c.bot_status NOT IN ('left', 'kicked')
              AND ($2::BIGINT IS NULL OR c.chat_id = $2)
        ),
        windows AS (
            SELECT
                s.*,
                ($1::date::timestamp AT TIME ZONE s.tz_name) AS day_start_utc,
                ((($1::date + 1)::timestamp) AT TIME ZONE s.tz_name) AS day_end_utc,
                ((($1::date::timestamp + INTERVAL '12 hours')) AT TIME ZONE s.tz_name) AS midday_utc
            FROM scoped s
        )
        SELECT
            w.chat_id,
            w.title,
            w.archive_texts,
            w.module_stats,
            w.module_reputation,
            w.module_quotes,
            w.daily_summary_remarks_enabled,
            w.module_daily,
            w.module_challenges,
            w.module_fun,
            w.module_miniapp,
            w.day_start_utc,
            w.day_end_utc,
            EXTRACT(EPOCH FROM ((w.midday_utc AT TIME ZONE w.tz_name) - (w.midday_utc AT TIME ZONE 'UTC')))::INT AS tz_offset_secs
        FROM windows w
        ORDER BY w.chat_id
        "#,
    )
    .bind(target_date)
    .bind(only_chat_id)
    .fetch_all(pool)
    .await?;

    let mut reports = Vec::with_capacity(rows.len());
    let now_utc = Utc::now();
    let breaker = Arc::new(SummaryBatchBreaker::default());
    let breaker_ref: &SummaryBatchBreaker = &breaker;
    let run = |row| {
        regenerate_one_summary(
            pool,
            llm_http,
            openai_oauth,
            ai_cost,
            cfg,
            target_date,
            now_utc,
            breaker_ref,
            row,
        )
    };

    let mut queue = rows.into_iter();
    for row in queue.by_ref() {
        if let Some((report, llm_called)) = run(row).await? {
            reports.push(report);
            if llm_called {
                break;
            }
        }
    }

    let mut rest = stream::iter(queue).map(run).buffer_unordered(2);
    while let Some(result) = rest.next().await {
        if let Some((report, _)) = result? {
            reports.push(report);
        }
    }
    reports.sort_by_key(|r| r.chat_id);

    Ok(reports)
}

#[allow(clippy::too_many_arguments)]
async fn regenerate_one_summary(
    pool: &sqlx::PgPool,
    llm_http: &reqwest::Client,
    openai_oauth: Option<&crate::features::ai_summary::OpenAiOAuthStore>,
    ai_cost: &crate::db::llm_cost::LlmCostTracker,
    cfg: &crate::config::AppConfig,
    target_date: NaiveDate,
    now_utc: DateTime<Utc>,
    breaker: &SummaryBatchBreaker,
    row: SilentRegenChatRow,
) -> AppResult<Option<(RegeneratedSummaryReport, bool)>> {
    let mut llm_called = false;
    {
        // Refuse regenerating future dates that have not started yet in the chat's local timezone.
        if row.day_start_utc > now_utc {
            return Ok(None);
        }
        let daily_msgs = count_report_messages(
            pool,
            row.chat_id,
            row.day_start_utc,
            row.day_end_utc,
            row.module_stats,
        )
        .await?;

        if daily_msgs < MIN_DAILY_SUMMARY_MESSAGES {
            return Ok(None);
        }

        let modules = ChatModules {
            stats: row.module_stats,
            reputation: row.module_reputation,
            quotes: row.module_quotes,
            daily: row.module_daily,
            challenges: row.module_challenges,
            fun: row.module_fun,
            miniapp: row.module_miniapp,
        };

        let mut provider: &'static str = "local";
        let mut model = "local".to_owned();
        let mut status: &'static str = "ok";
        let mut tokens_in = 0i32;
        let mut tokens_out = 0i32;
        let mut latency_ms = 0i32;
        let mut error_class: Option<String> = None;

        // Меряем не-AI часть сводки до генерации AI, чтобы выдать AI-блоку точный
        // UTF-16 бюджет (общий хелпер считает остаток от лимита Telegram).
        let profanity_highlight: Option<String> = {
            #[cfg(feature = "stats")]
            {
                if row.module_stats
                    && let Ok(Some(hl)) = crate::db::profanity::get_chat_daily_profanity_highlights(
                        pool,
                        row.chat_id,
                        target_date,
                    )
                    .await
                {
                    format_daily_profanity_highlight(&hl)
                } else {
                    None
                }
            }
            #[cfg(not(feature = "stats"))]
            {
                None
            }
        };

        let non_ai_res = build_daily_summary_html(
            pool,
            row.chat_id,
            &row.title,
            modules,
            daily_msgs,
            row.day_start_utc,
            row.day_end_utc,
            target_date,
            None,
            profanity_highlight.as_deref(),
            None,
        )
        .await;

        let ai_section = if cfg.summary.enabled && row.archive_texts {
            let utc_today = Utc::now().date_naive();
            let stage1_budget_blocked =
                is_stage1_all_budget_blocked(&cfg.summary, ai_cost, utc_today);
            let fallback_allowed_and_unblocked = cfg.summary.allow_fallback_provider
                && !cfg.llm.api_key.trim().is_empty()
                && !ai_cost.is_budget_exceeded_for(
                    utc_today,
                    crate::features::ai_summary::infer_summary_provider(
                        cfg.llm.base_url.trim(),
                        &cfg.summary.fallback_model,
                    ),
                    &cfg.summary.fallback_model,
                );
            if stage1_budget_blocked && !fallback_allowed_and_unblocked {
                if daily_msgs >= cfg.summary.min_messages as i64 {
                    let _ = crate::db::llm_cost::record_quota_denial(
                        pool,
                        utc_today,
                        crate::db::llm_cost::QUOTA_SCOPE_GLOBAL,
                        0,
                        "summary",
                    )
                    .await;
                }
                status = "quota_exceeded";
                error_class = Some("budget".to_owned());
                None
            } else {
                let max_ai_utf16 = compute_ai_section_utf16_budget(
                    &non_ai_res,
                    row.daily_summary_remarks_enabled,
                    row.chat_id,
                );
                match max_ai_utf16 {
                    None => {
                        // Не-AI секции занимают слишком много UTF-16 единиц:
                        // пропускаем LLM и отдаем локальный fallback.
                        status = "fallback_local";
                        error_class = Some("over_budget".to_owned());
                        None
                    }
                    Some(budget) => {
                        let mut effective_summary_cfg = cfg.summary.clone();
                        effective_summary_cfg.allow_fallback_provider =
                            fallback_allowed_and_unblocked;
                        let oauth_opt = if stage1_budget_blocked {
                            effective_summary_cfg.base_url = None;
                            effective_summary_cfg.api_key.clear();
                            None
                        } else {
                            openai_oauth
                        };
                        let skip_primary = breaker.is_open() && fallback_allowed_and_unblocked;
                        let ai_res = crate::features::ai_summary::generate_daily_ai_summary(
                            pool,
                            llm_http,
                            oauth_opt,
                            &effective_summary_cfg,
                            &cfg.llm,
                            row.chat_id,
                            target_date,
                            row.day_start_utc,
                            row.day_end_utc,
                            row.tz_offset_secs,
                            Some(ai_cost),
                            row.daily_summary_remarks_enabled,
                            budget,
                            SummaryRunOptions {
                                origin: "regen",
                                skip_primary,
                            },
                        )
                        .await;
                        llm_called = !ai_res.attempts.is_empty();
                        if !skip_primary
                            && !stage1_budget_blocked
                            && ai_res.error_class.as_deref() != Some("budget")
                            && ai_res.status != "quota_exceeded"
                            && ai_res.messages_considered >= cfg.summary.min_messages as i32
                        {
                            breaker.record_primary_outcome(
                                ai_res.status == "ok",
                                ai_res.primary_error_class,
                            );
                        }
                        alert_summary_failures(ai_res.status, ai_res.primary_error_class);
                        provider = ai_res.provider;
                        model = ai_res.model;
                        status = ai_res.status;
                        tokens_in = ai_res.tokens_in;
                        tokens_out = ai_res.tokens_out;
                        latency_ms = ai_res.latency_ms;
                        error_class = ai_res.error_class;
                        ai_res.html_section
                    }
                }
            }
        } else {
            None
        };

        let html_opt = build_daily_summary_html(
            pool,
            row.chat_id,
            &row.title,
            modules,
            daily_msgs,
            row.day_start_utc,
            row.day_end_utc,
            target_date,
            ai_section.as_deref(),
            profanity_highlight.as_deref(),
            None,
        )
        .await?;

        // Safety guard: when AI summary was expected (`summary.enabled && archive_texts`) and
        // failed or was budget-blocked (`ai_section.is_none()`), never clobber an already saved
        // snapshot for `(chat_id, target_date)` with a degraded stats-only fallback.
        let ai_expected_but_missing =
            cfg.summary.enabled && row.archive_texts && ai_section.is_none();
        let existing_snapshot: bool = if ai_expected_but_missing {
            sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM public.chat_daily_summaries WHERE chat_id = $1 AND summary_date = $2)",
            )
            .bind(row.chat_id)
            .bind(target_date)
            .fetch_one(pool)
            .await?
        } else {
            false
        };

        let (saved, html_chars) = if existing_snapshot {
            (false, 0)
        } else if let Some(html) = html_opt {
            let chars = html.chars().count();
            crate::features::ai_summary::save_daily_summary_with_origin(
                pool,
                row.chat_id,
                target_date,
                &html,
                "regen",
            )
            .await?;
            (true, chars)
        } else {
            (false, 0)
        };

        Ok(Some((
            RegeneratedSummaryReport {
                chat_id: row.chat_id,
                summary_date: target_date,
                daily_msgs,
                provider,
                model,
                status,
                tokens_in,
                tokens_out,
                latency_ms,
                html_chars,
                saved,
                error_class,
            },
            llm_called,
        )))
    }
}

#[allow(clippy::too_many_arguments)]
async fn build_daily_summary_html(
    pool: &sqlx::PgPool,
    chat_id: i64,
    chat_title: &str,
    modules: ChatModules,
    daily_msgs: i64,
    day_start_utc: DateTime<Utc>,
    day_end_utc: DateTime<Utc>,
    local_date: NaiveDate,
    ai_section: Option<&str>,
    profanity_highlight: Option<&str>,
    achievements_section: Option<&str>,
) -> AppResult<Option<String>> {
    let mut sections: Vec<String> = Vec::new();
    let has_ai_section = ai_section.map(str::trim).is_some_and(|s| !s.is_empty());
    if let Some(ai_text) = ai_section.map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(ai_text.to_owned());
    }

    let mut detail_lines: Vec<String> = Vec::new();

    if modules.stats && cfg!(feature = "stats") {
        let top_members = sqlx::query_as::<_, NamedCount>(
            r#"
            SELECT
                COALESCE(
                    NULLIF(TRIM(CONCAT_WS(' ', u.first_name, u.last_name)), ''),
                    NULLIF(u.username, ''),
                    'id:' || m.user_id::TEXT
                ) AS display_name,
                COUNT(*)::BIGINT AS cnt
            FROM messages m
            LEFT JOIN users u ON u.user_id = m.user_id
            WHERE m.chat_id = $1
              AND m.created_at >= $2
              AND m.created_at < $3
              AND m.analytics_counted = TRUE
              AND m.user_id IS NOT NULL
            GROUP BY m.user_id, u.first_name, u.last_name, u.username
            ORDER BY cnt DESC, m.user_id ASC
            LIMIT 3
            "#,
        )
        .bind(chat_id)
        .bind(day_start_utc)
        .bind(day_end_utc)
        .fetch_all(pool)
        .await?;

        if !top_members.is_empty() {
            let podium: Vec<String> = top_members
                .iter()
                .enumerate()
                .map(|(idx, m)| {
                    let medal = match idx {
                        0 => "🥇",
                        1 => "🥈",
                        _ => "🥉",
                    };
                    format!(
                        "{medal} {} ({})",
                        escape_html(&m.display_name.replace('@', "＠")),
                        format_number(m.cnt),
                    )
                })
                .collect();
            detail_lines.push(podium.join(" · "));
        }
    }

    if modules.reputation && cfg!(feature = "reputation") {
        let top_rep = sqlx::query_as::<_, NamedCount>(
            r#"
            SELECT
                COALESCE(
                    NULLIF(TRIM(CONCAT_WS(' ', u.first_name, u.last_name)), ''),
                    NULLIF(u.username, ''),
                    'id:' || rl.target_id::TEXT
                ) AS display_name,
                SUM(rl.delta)::BIGINT AS cnt
            FROM rep_ledger rl
            LEFT JOIN users u ON u.user_id = rl.target_id
            WHERE rl.chat_id = $1
              AND rl.created_at >= $2
              AND rl.created_at < $3
              AND rl.delta > 0
            GROUP BY rl.target_id, u.first_name, u.last_name, u.username
            ORDER BY cnt DESC, rl.target_id ASC
            LIMIT 3
            "#,
        )
        .bind(chat_id)
        .bind(day_start_utc)
        .bind(day_end_utc)
        .fetch_all(pool)
        .await?;

        if !top_rep.is_empty() {
            let rep_parts: Vec<String> = top_rep
                .iter()
                .map(|r| {
                    format!(
                        "{} (+{})",
                        escape_html(&r.display_name.replace('@', "＠")),
                        format_number(r.cnt),
                    )
                })
                .collect();
            detail_lines.push(format!("⭐️ Репутация · {}", rep_parts.join(" · ")));
        }
    }

    if modules.quotes && cfg!(feature = "quotes") {
        let saved_quotes: i64 = sqlx::query_scalar(
            r#"
            SELECT COUNT(*)::BIGINT
            FROM sticker_pack_items spi
            JOIN sticker_packs sp ON sp.id = spi.pack_id
            WHERE sp.chat_id = $1
              AND spi.created_at >= $2
              AND spi.created_at < $3
            "#,
        )
        .bind(chat_id)
        .bind(day_start_utc)
        .bind(day_end_utc)
        .fetch_one(pool)
        .await?;
        if saved_quotes > 0 {
            detail_lines.push(format!(
                "💬 Стикерпак · +<b>{}</b> {}",
                format_number(saved_quotes),
                plural_ru(saved_quotes, "стикер", "стикера", "стикеров"),
            ));
        }
    }

    if modules.daily && cfg!(feature = "daily") {
        // Только сегодняшние сыгранные розыгрыши: roll_date = локальная дата чата.
        let daily_rows = sqlx::query_as::<_, DailyDigestRow>(
            r#"
            SELECT
                r.game_kind,
                COALESCE(
                    NULLIF(TRIM(CONCAT_WS(' ', u.first_name, u.last_name)), ''),
                    NULLIF(u.username, ''),
                    'id:' || r.winner_user_id::TEXT
                ) AS display_name,
                COUNT(*)::BIGINT AS cnt
            FROM daily_game_rolls r
            LEFT JOIN users u ON u.user_id = r.winner_user_id
            WHERE r.chat_id = $1
              AND r.revealed = TRUE
              AND r.roll_date = $2
            GROUP BY r.game_kind, r.winner_user_id, u.first_name, u.last_name, u.username
            ORDER BY r.game_kind ASC, cnt DESC, r.winner_user_id ASC
            "#,
        )
        .bind(chat_id)
        .bind(local_date)
        .fetch_all(pool)
        .await?;

        let mut game_parts: Vec<String> = Vec::new();
        for r in &daily_rows {
            let safe_name = r.display_name.replace('@', "＠");
            let name = escape_html(&safe_name);
            match r.game_kind.as_str() {
                "human" => game_parts.push(format!("👑 Человек дня {name}")),
                "pidor" => game_parts.push(format!("🌈 Пидор дня {name}")),
                _ => {}
            }
        }
        if !game_parts.is_empty() {
            detail_lines.push(format!("🎲 Итоги игр дня · {}", game_parts.join(" · ")));
        }
    }

    if modules.challenges && cfg!(feature = "challenges") {
        let active_nomat: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)::BIGINT FROM nofuck_challenges WHERE chat_id = $1 AND active = TRUE",
        )
        .bind(chat_id)
        .fetch_one(pool)
        .await?;
        if active_nomat > 0 {
            detail_lines.push(format!(
                "👮‍♂️ Без мата · держатся <b>{}</b> {}",
                active_nomat,
                plural_ru(active_nomat, "участник", "участника", "участников"),
            ));
        }
    }

    if let Some(hl) = profanity_highlight.map(str::trim).filter(|s| !s.is_empty()) {
        detail_lines.push(hl.to_owned());
    }

    if let Some(ach_text) = achievements_section
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        detail_lines.push(ach_text.to_owned());
    }

    if modules.stats && cfg!(feature = "stats") {
        let head = format!(
            "📊 <b>{} {} за сутки</b>",
            format_number(daily_msgs),
            plural_ru(daily_msgs, "сообщение", "сообщения", "сообщений"),
        );
        if detail_lines.is_empty() {
            sections.push(head);
        } else {
            sections.push(format!(
                "{head}\n<blockquote expandable>{}</blockquote>",
                detail_lines.join("\n")
            ));
        }
    } else if !detail_lines.is_empty() {
        if has_ai_section || detail_lines.len() >= 3 {
            sections.push(format!(
                "<blockquote expandable>{}</blockquote>",
                detail_lines.join("\n")
            ));
        } else {
            sections.push(detail_lines.join("\n"));
        }
    }

    if sections.is_empty() {
        return Ok(None);
    }

    Ok(Some(format!(
        "🌙 <b>Итоги за {} · {}</b>\n\n{}\n\n<i>/summary · /settings</i>",
        local_date.format("%d.%m.%Y"),
        escape_html(chat_title),
        sections.join("\n\n"),
    )))
}

#[derive(FromRow)]
struct NamedCount {
    display_name: String,
    cnt: i64,
}

#[derive(FromRow)]
struct DailyDigestRow {
    game_kind: String,
    display_name: String,
    cnt: i64,
}

async fn build_weekly_digest_html(
    pool: &sqlx::PgPool,
    chat_id: i64,
    chat_title: &str,
    modules: ChatModules,
    weekly_msgs: i64,
    window: std::ops::Range<DateTime<Utc>>,
    local_date: NaiveDate,
) -> AppResult<Option<String>> {
    let since = window.start;
    let mut sections: Vec<String> = Vec::new();

    if modules.stats && cfg!(feature = "stats") {
        let top_members = sqlx::query_as::<_, NamedCount>(
            r#"
            SELECT
                COALESCE(
                    NULLIF(TRIM(CONCAT_WS(' ', u.first_name, u.last_name)), ''),
                    NULLIF(u.username, ''),
                    'id:' || m.user_id::TEXT
                ) AS display_name,
                COUNT(*)::BIGINT AS cnt
            FROM messages m
            LEFT JOIN users u ON u.user_id = m.user_id
            WHERE m.chat_id = $1
              AND m.created_at >= $2
              AND m.created_at < $3
              AND m.analytics_counted = TRUE
              AND m.user_id IS NOT NULL
            GROUP BY m.user_id, u.first_name, u.last_name, u.username
            ORDER BY cnt DESC, m.user_id ASC
            LIMIT 3
            "#,
        )
        .bind(chat_id)
        .bind(since)
        .bind(window.end)
        .fetch_all(pool)
        .await?;

        let mut block = format!(
            "📊 <b>Активность:</b> {} {}\n",
            format_number(weekly_msgs),
            plural_ru(weekly_msgs, "сообщение", "сообщения", "сообщений"),
        );
        for (idx, m) in top_members.iter().enumerate() {
            let medal = match idx {
                0 => "🥇",
                1 => "🥈",
                _ => "🥉",
            };
            block.push_str(&format!(
                "{medal} {} ({})\n",
                escape_html(&m.display_name.replace('@', "＠")),
                format_number(m.cnt),
            ));
        }
        sections.push(block.trim_end().to_owned());
    }

    if modules.reputation && cfg!(feature = "reputation") {
        let top_rep = sqlx::query_as::<_, NamedCount>(
            r#"
            SELECT
                COALESCE(
                    NULLIF(TRIM(CONCAT_WS(' ', u.first_name, u.last_name)), ''),
                    NULLIF(u.username, ''),
                    'id:' || rl.target_id::TEXT
                ) AS display_name,
                SUM(rl.delta)::BIGINT AS cnt
            FROM rep_ledger rl
            LEFT JOIN users u ON u.user_id = rl.target_id
            WHERE rl.chat_id = $1
              AND rl.created_at >= $2
              AND rl.delta > 0
            GROUP BY rl.target_id, u.first_name, u.last_name, u.username
            ORDER BY cnt DESC, rl.target_id ASC
            LIMIT 3
            "#,
        )
        .bind(chat_id)
        .bind(since)
        .fetch_all(pool)
        .await?;

        if !top_rep.is_empty() {
            let mut block = "⭐️ <b>Лидеры репутации за неделю:</b>\n".to_owned();
            for (idx, r) in top_rep.iter().enumerate() {
                block.push_str(&format!(
                    "{}. {} (+{})\n",
                    idx + 1,
                    escape_html(&r.display_name.replace('@', "＠")),
                    format_number(r.cnt),
                ));
            }
            sections.push(block.trim_end().to_owned());
        }
    }

    if modules.quotes && cfg!(feature = "quotes") {
        let saved_quotes: i64 = sqlx::query_scalar(
            r#"
            SELECT COUNT(*)::BIGINT
            FROM sticker_pack_items spi
            JOIN sticker_packs sp ON sp.id = spi.pack_id
            WHERE sp.chat_id = $1
              AND spi.created_at >= $2
            "#,
        )
        .bind(chat_id)
        .bind(since)
        .fetch_one(pool)
        .await?;
        if saved_quotes > 0 {
            sections.push(format!(
                "💬 <b>Цитаты:</b> в стикерпак чата добавлено <b>{}</b> {}",
                format_number(saved_quotes),
                plural_ru(saved_quotes, "стикер", "стикера", "стикеров"),
            ));
        }
    }

    if modules.daily && cfg!(feature = "daily") {
        // Ровно 7 локальных календарных дней: (local_date - 7, local_date].
        let daily_rows = sqlx::query_as::<_, DailyDigestRow>(
            r#"
            SELECT
                r.game_kind,
                COALESCE(
                    NULLIF(TRIM(CONCAT_WS(' ', u.first_name, u.last_name)), ''),
                    NULLIF(u.username, ''),
                    'id:' || r.winner_user_id::TEXT
                ) AS display_name,
                COUNT(*)::BIGINT AS cnt
            FROM daily_game_rolls r
            LEFT JOIN users u ON u.user_id = r.winner_user_id
            WHERE r.chat_id = $1
              AND r.revealed = TRUE
              AND r.roll_date > ($2::date - 7)
              AND r.roll_date <= $2::date
            GROUP BY r.game_kind, r.winner_user_id, u.first_name, u.last_name, u.username
            ORDER BY r.game_kind ASC, cnt DESC, r.winner_user_id ASC
            "#,
        )
        .bind(chat_id)
        .bind(local_date)
        .fetch_all(pool)
        .await?;
        let human_top: Vec<_> = daily_rows
            .iter()
            .filter(|r| r.game_kind == "human")
            .take(2)
            .collect();
        let pidor_top: Vec<_> = daily_rows
            .iter()
            .filter(|r| r.game_kind == "pidor")
            .take(2)
            .collect();
        if !human_top.is_empty() || !pidor_top.is_empty() {
            let mut block = "🎲 <b>Итоги игр дня:</b>\n".to_owned();
            for r in human_top {
                block.push_str(&format!(
                    "👑 Человек дня: {} ({} {})\n",
                    escape_html(&r.display_name.replace('@', "＠")),
                    r.cnt,
                    plural_ru(r.cnt, "раз", "раза", "раз"),
                ));
            }
            for r in pidor_top {
                block.push_str(&format!(
                    "🌈 Пидор дня: {} ({} {})\n",
                    escape_html(&r.display_name.replace('@', "＠")),
                    r.cnt,
                    plural_ru(r.cnt, "раз", "раза", "раз"),
                ));
            }
            sections.push(block.trim_end().to_owned());
        }
    }

    if modules.challenges && cfg!(feature = "challenges") {
        let active_nomat: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)::BIGINT FROM nofuck_challenges WHERE chat_id = $1 AND active = TRUE",
        )
        .bind(chat_id)
        .fetch_one(pool)
        .await?;
        if active_nomat > 0 {
            sections.push(format!(
                "👮‍♂️ <b>Без мата:</b> сейчас держатся <b>{}</b> {}",
                active_nomat,
                plural_ru(active_nomat, "участник", "участника", "участников"),
            ));
        }
    }

    if sections.is_empty() {
        return Ok(None);
    }

    Ok(Some(format!(
        "🗞 <b>Итоги недели: {}</b>\n\n{}\n\nОтключить дайджест: /settings",
        escape_html(chat_title),
        sections.join("\n\n"),
    )))
}

#[cfg(feature = "miniapp")]
#[derive(FromRow)]
struct DueQuizSummaryChat {
    chat_id: i64,
    title: Option<String>,
    home_thread_id: Option<i64>,
    local_date: NaiveDate,
}

#[cfg(feature = "miniapp")]
#[derive(FromRow)]
struct QuizSummaryPlayer {
    display_name: String,
    score: i32,
    correct_count: i16,
    total_count: i16,
    result_grid: String,
}

/// Отправляет один тихий вечерний итог «Цитаты дня» в 21:00 по времени чата,
/// только если за день сыграли минимум 3 участника.
#[cfg(feature = "miniapp")]
pub async fn run_daily_quiz_summary_tick(
    bot: &AppBot,
    state: &AppState,
    now: DateTime<Utc>,
) -> AppResult<usize> {
    let pool = state.db.pool();
    let candidates: Vec<DueQuizSummaryChat> = sqlx::query_as(
        r#"
        WITH valid_tz AS MATERIALIZED (
            SELECT name FROM pg_timezone_names
        ),
        chat_local AS (
            SELECT
                c.chat_id,
                c.title,
                c.home_thread_id,
                c.quiz_last_summary_date,
                ($1 AT TIME ZONE COALESCE(
                    (SELECT p.name FROM daily_game_settings d
                     JOIN valid_tz p ON p.name = d.timezone
                     WHERE d.chat_id = c.chat_id),
                    'Europe/Moscow'
                )) AS local_ts
            FROM chats c
            WHERE c.chat_type IN ('group', 'supergroup')
              AND c.module_miniapp = TRUE
              AND c.bot_status NOT IN ('left', 'kicked')
        )
        SELECT cl.chat_id, cl.title, cl.home_thread_id, cl.local_ts::date AS local_date
        FROM chat_local cl
        WHERE EXTRACT(HOUR FROM cl.local_ts) >= 21
          AND (cl.quiz_last_summary_date IS NULL OR cl.quiz_last_summary_date < cl.local_ts::date)
          AND (
              SELECT COUNT(*) FROM quote_game_daily_scores s
              WHERE s.chat_id = cl.chat_id AND s.round_date = cl.local_ts::date
          ) >= 3
        ORDER BY cl.chat_id
        LIMIT $2
        "#,
    )
    .bind(now)
    .bind(SCHEDULER_BATCH_LIMIT)
    .fetch_all(pool)
    .await?;

    let mut sent = 0usize;
    let mut handled_chat_ids: HashSet<i64> = HashSet::new();
    for cand in candidates {
        if handled_chat_ids.contains(&cand.chat_id) {
            continue;
        }
        let claimed: Option<i64> = sqlx::query_scalar(
            r#"
            UPDATE chats
            SET quiz_last_summary_date = $2, updated_at = NOW()
            WHERE chat_id = $1
              AND module_miniapp = TRUE
              AND (quiz_last_summary_date IS NULL OR quiz_last_summary_date < $2)
            RETURNING chat_id
            "#,
        )
        .bind(cand.chat_id)
        .bind(cand.local_date)
        .fetch_optional(pool)
        .await?;
        if claimed.is_none() {
            continue;
        }

        let top: Vec<QuizSummaryPlayer> = sqlx::query_as(
            r#"
            SELECT
                COALESCE(NULLIF(TRIM(CONCAT_WS(' ', u.first_name, u.last_name)), ''), '@' || u.username, 'Участник') AS display_name,
                s.score,
                s.correct_count,
                s.total_count,
                s.result_grid
            FROM quote_game_daily_scores s
            JOIN users u ON u.user_id = s.user_id
            WHERE s.chat_id = $1 AND s.round_date = $2
            ORDER BY s.score DESC, s.duration_ms ASC
            LIMIT 5
            "#,
        )
        .bind(cand.chat_id)
        .bind(cand.local_date)
        .fetch_all(pool)
        .await?;
        if top.len() < 3 {
            continue;
        }

        let total_players: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM quote_game_daily_scores WHERE chat_id = $1 AND round_date = $2",
        )
        .bind(cand.chat_id)
        .bind(cand.local_date)
        .fetch_one(pool)
        .await
        .unwrap_or(top.len() as i64);

        let title = cand.title.as_deref().unwrap_or("Чат");
        let mut html = format!(
            "🎯 <b>Итоги «Цитаты дня» · {}</b>\n<i>Сыграли {} {}</i>\n\n",
            escape_html(title),
            total_players,
            plural_ru(total_players, "участник", "участника", "участников")
        );
        let medals = ["🥇", "🥈", "🥉", "4.", "5."];
        for (i, p) in top.iter().enumerate() {
            let medal = medals.get(i).copied().unwrap_or("•");
            html.push_str(&format!(
                "{medal} <b>{}</b>: {} очк. ({}/{}) {}\n",
                escape_html(&p.display_name),
                p.score,
                p.correct_count,
                p.total_count,
                p.result_grid
            ));
        }
        html.push_str("\nНовый раунд откроется завтра в /app.");

        let tid = home_thread(cand.home_thread_id);
        match send_content_html_migrating(
            bot,
            state,
            cand.chat_id,
            tid,
            &html,
            None,
            Duration::from_secs(crate::bot::telegram::CONTENT_AUTO_CLEANUP_SECS),
            &mut handled_chat_ids,
        )
        .await
        {
            MigratingSendOutcome::Sent { .. } => sent += 1,
            MigratingSendOutcome::DuplicateSkipped => {}
            MigratingSendOutcome::Failed {
                err,
                effective_chat_id,
                ..
            } => {
                warn!(
                    chat_id = effective_chat_id,
                    error = %err,
                    "failed sending daily quiz summary"
                );
            }
        }
    }
    Ok(sent)
}

#[cfg(test)]
mod breaker_tests {
    use super::SummaryBatchBreaker;

    #[test]
    fn trips_only_on_two_consecutive_upstream_failures() {
        let b = SummaryBatchBreaker::default();
        b.record_primary_outcome(false, Some("timeout"));
        assert!(!b.is_open());
        b.record_primary_outcome(true, None);
        b.record_primary_outcome(false, Some("http_429"));
        assert!(!b.is_open());
        b.record_primary_outcome(false, Some("http_402"));
        assert!(b.is_open());
    }

    #[test]
    fn ignores_content_errors() {
        let b = SummaryBatchBreaker::default();
        b.record_primary_outcome(false, Some("timeout"));
        b.record_primary_outcome(false, Some("invalid_json"));
        b.record_primary_outcome(false, Some("timeout"));
        assert!(!b.is_open());
        for class in ["ungrounded", "invalid_json", "ungrounded"] {
            b.record_primary_outcome(false, Some(class));
        }
        assert!(!b.is_open());
    }
}
