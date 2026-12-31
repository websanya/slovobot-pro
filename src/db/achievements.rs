//! PostgreSQL-слой системы чатовых достижений: синхронизация, backfill, витрина и доставка.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use moka::future::Cache;
use serde::Serialize;
use sqlx::{PgConnection, PgPool};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::db::stats::AdvisoryLockGuard;
use crate::error::{AppError, AppResult};
use crate::features::achievements::{
    ACHIEVEMENTS, AchievementDelivery, AchievementGroup, AchievementRarity, ActivityProgressState,
    CLEAN_SPEECH_STREAK_DAYS, COMEBACK_POST_ACTIVE_DAYS, PendingAnnouncement, QUIZ_STREAK_DAYS,
    SUMMARY_WINDOW_HOURS, UnlockedBadgeSummary, find_tier, fold_daily_activity,
    is_system_or_bot_user, max_clean_speech_streak, max_consecutive_dates, overlay_today_activity,
};

pub const ACHIEVEMENTS_BACKFILL_TASK: &str = "achievements_v1_13";
pub const ACHIEVEMENTS_BACKFILL_FINGERPRINT: &str = "v1.14.0-mvp20-resumable";

const ACHIEVEMENTS_BACKFILL_LOCK_KEY: i64 = 0x51A0_B070_0013_0034;
const ACHIEVEMENT_USER_LOCK_SALT: u64 = 0xA11E_7E00_1300_3400;
const BACKFILL_USERS_PER_BATCH: i64 = 250;
const RARITY_CACHE_TTL_SECS: u64 = 600;
const RARE_POST_COOLDOWN_HOURS: i64 = 24;
const SYSTEM_UIDS: [i64; 3] = [777_000, 1_087_968_824, 136_817_688];

fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = x;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

pub fn user_achievement_lock_key(chat_id: i64, user_id: i64) -> i64 {
    let mut h = ACHIEVEMENT_USER_LOCK_SALT;
    h = mix64(h ^ (chat_id as u64));
    h = mix64(h ^ (user_id as u64));
    if h == 0 {
        h = 1;
    }
    h as i64
}

pub(crate) async fn lock_user_achievements(
    conn: &mut PgConnection,
    chat_id: i64,
    user_id: i64,
) -> AppResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(user_achievement_lock_key(chat_id, user_id))
        .execute(conn)
        .await?;
    Ok(())
}

pub async fn is_backfill_completed(pool: &PgPool) -> AppResult<bool> {
    let row = sqlx::query_as::<_, (bool, Option<String>)>(
        "SELECT completed, fingerprint FROM backfill_progress WHERE task_name = $1",
    )
    .bind(ACHIEVEMENTS_BACKFILL_TASK)
    .fetch_optional(pool)
    .await?;
    Ok(matches!(
        row,
        Some((true, Some(fp))) if fp == ACHIEVEMENTS_BACKFILL_FINGERPRINT
    ))
}

pub async fn get_achievement_delivery(
    pool: &PgPool,
    chat_id: i64,
) -> AppResult<AchievementDelivery> {
    let raw: Option<String> =
        sqlx::query_scalar("SELECT achievement_delivery FROM chats WHERE chat_id = $1")
            .bind(chat_id)
            .fetch_optional(pool)
            .await?;
    Ok(AchievementDelivery::parse_db(
        raw.as_deref().unwrap_or("summary"),
    ))
}

pub async fn set_achievement_delivery(
    pool: &PgPool,
    chat_id: i64,
    delivery: AchievementDelivery,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE chats SET achievement_delivery = $2, updated_at = NOW() WHERE chat_id = $1",
    )
    .bind(chat_id)
    .bind(delivery.as_str())
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn is_achievement_muted(pool: &PgPool, chat_id: i64, user_id: i64) -> AppResult<bool> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM chat_achievement_mutes WHERE chat_id = $1 AND user_id = $2)",
    )
    .bind(chat_id)
    .bind(user_id)
    .fetch_one(pool)
    .await?;
    Ok(exists)
}

pub async fn set_achievement_muted(
    pool: &PgPool,
    chat_id: i64,
    user_id: i64,
    muted: bool,
) -> AppResult<()> {
    if muted {
        sqlx::query(
            "INSERT INTO chat_achievement_mutes (chat_id, user_id) VALUES ($1, $2) \
             ON CONFLICT (chat_id, user_id) DO NOTHING",
        )
        .bind(chat_id)
        .bind(user_id)
        .execute(pool)
        .await?;
    } else {
        sqlx::query("DELETE FROM chat_achievement_mutes WHERE chat_id = $1 AND user_id = $2")
            .bind(chat_id)
            .bind(user_id)
            .execute(pool)
            .await?;
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct AchievementProgressSnapshot {
    pub achievement_id: &'static str,
    pub group: AchievementGroup,
    pub emoji: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub is_secret: bool,
    pub unlocked_level: i16,
    pub next_level: Option<i16>,
    pub current_value: i64,
    pub target_value: Option<i64>,
    pub rarity: AchievementRarity,
    pub chat_percent: Option<f32>,
    pub unlocked_at: Option<DateTime<Utc>>,
    pub backfilled: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct UserAchievementsShowcase {
    pub unlocked_unique: usize,
    pub total_catalog: usize,
    pub badges: Vec<UnlockedBadgeSummary>,
    pub items: Vec<AchievementProgressSnapshot>,
    pub muted: bool,
    pub delivery: AchievementDelivery,
    pub backfill_completed: bool,
}

#[derive(Debug, Clone, Default)]
pub struct SyncOutcome {
    pub newly_unlocked: Vec<(String, i16)>,
}

#[derive(Debug, Clone, Default)]
struct UserMetrics {
    active_days: i32,
    capped_msgs: i32,
    veteran_days: i64,
    comeback_post_pause_days: i16,
    words: i64,
    multiformat_count: i64,
    quotes_saved: i64,
    quotes_authors: i64,
    quotes_days: i64,
    archive_texts: bool,
    fund_items: i64,
    fund_savers: i64,
    daily_wins: i64,
    daily_combo: bool,
    rep_any: bool,
    rep_targets: i64,
    rep_days: i64,
    rep_favor_givers: i64,
    nofuck_level: i16,
    nofuck_best_secs: i64,
    clean_streak: i32,
    quiz_run: bool,
    quiz_perfect: i64,
    quiz_day_streak: i32,
}

fn nofuck_window_level(secs: i64, msgs: i64) -> i16 {
    if secs >= 604_800 && msgs >= 100 {
        2
    } else if secs >= 86_400 && msgs >= 20 {
        1
    } else {
        0
    }
}

fn achieved_levels(m: &UserMetrics) -> Vec<(&'static str, i16)> {
    let mut out = Vec::new();
    let mut push = |id: &'static str, lvl: i16| {
        if lvl > 0 {
            out.push((id, lvl));
        }
    };

    // 1. stats_regular
    let lvl = if m.active_days >= 100 {
        3
    } else if m.active_days >= 30 {
        2
    } else if m.active_days >= 7 {
        1
    } else {
        0
    };
    push("stats_regular", lvl);

    // 2. stats_voice
    let lvl = if m.capped_msgs >= 10_000 {
        3
    } else if m.capped_msgs >= 2_500 {
        2
    } else if m.capped_msgs >= 500 {
        1
    } else {
        0
    };
    push("stats_voice", lvl);

    // 3. stats_erudite
    let lvl = if m.words >= 7_000 && m.active_days >= 90 {
        2
    } else if m.words >= 2_000 && m.active_days >= 30 {
        1
    } else {
        0
    };
    push("stats_erudite", lvl);

    // 4. stats_multiformat
    push("stats_multiformat", i16::from(m.multiformat_count >= 6));

    // 5. stats_veteran
    let lvl = if m.veteran_days >= 365 && m.active_days >= 60 {
        2
    } else if m.veteran_days >= 180 && m.active_days >= 30 {
        1
    } else {
        0
    };
    push("stats_veteran", lvl);

    // 6. stats_comeback
    push(
        "stats_comeback",
        i16::from(m.comeback_post_pause_days >= COMEBACK_POST_ACTIVE_DAYS),
    );

    // 7. quotes_first_find
    push("quotes_first_find", i16::from(m.quotes_saved >= 1));

    // 8. quotes_curator
    let lvl = if m.quotes_saved >= 30 && m.quotes_authors >= 10 && m.quotes_days >= 15 {
        2
    } else if m.quotes_saved >= 10 && m.quotes_authors >= 5 && m.quotes_days >= 5 {
        1
    } else {
        0
    };
    push("quotes_curator", lvl);

    // 9/10. quote fund (only when archive_texts is enabled)
    if m.archive_texts {
        push("quotes_in_fund", i16::from(m.fund_items >= 1));
        push(
            "quotes_golden_voice",
            i16::from(m.fund_items >= 10 && m.fund_savers >= 3),
        );
    }

    // 11. daily_winner
    push("daily_winner", i16::from(m.daily_wins >= 1));

    // 12. daily_combo
    push("daily_combo", i16::from(m.daily_combo));

    // 13. rep_first_plus
    push("rep_first_plus", i16::from(m.rep_any));

    // 14. rep_kind_giver
    let lvl = if m.rep_targets >= 25 && m.rep_days >= 15 {
        2
    } else if m.rep_targets >= 10 && m.rep_days >= 5 {
        1
    } else {
        0
    };
    push("rep_kind_giver", lvl);

    // 15. rep_favorite
    let lvl = if m.rep_favor_givers >= 25 {
        2
    } else if m.rep_favor_givers >= 10 {
        1
    } else {
        0
    };
    push("rep_favorite", lvl);

    // 16. nofuck_streak
    push("nofuck_streak", m.nofuck_level);

    // 17. clean_speech
    push(
        "clean_speech",
        i16::from(m.clean_streak >= CLEAN_SPEECH_STREAK_DAYS as i32),
    );

    // 18. quiz_first_run
    push("quiz_first_run", i16::from(m.quiz_run));

    // 19. quiz_perfect_daily
    push("quiz_perfect_daily", i16::from(m.quiz_perfect >= 1));

    // 20. quiz_five_days
    push(
        "quiz_five_days",
        i16::from(m.quiz_day_streak >= QUIZ_STREAK_DAYS as i32),
    );

    out
}

fn primary_metric(achievement_id: &str, m: &UserMetrics) -> i64 {
    match achievement_id {
        "stats_regular" => i64::from(m.active_days),
        "stats_voice" => i64::from(m.capped_msgs),
        "stats_erudite" => m.words,
        "stats_multiformat" => m.multiformat_count,
        "stats_veteran" => m.veteran_days,
        "stats_comeback" => i64::from(m.comeback_post_pause_days),
        "quotes_first_find" | "quotes_curator" => m.quotes_saved,
        "quotes_in_fund" | "quotes_golden_voice" => m.fund_items,
        "daily_winner" => m.daily_wins,
        "daily_combo" => i64::from(m.daily_combo),
        "rep_first_plus" => i64::from(m.rep_any),
        "rep_kind_giver" => m.rep_targets,
        "rep_favorite" => m.rep_favor_givers,
        "nofuck_streak" => m.nofuck_best_secs / 3600,
        "clean_speech" => i64::from(m.clean_streak),
        "quiz_first_run" => i64::from(m.quiz_run),
        "quiz_perfect_daily" => m.quiz_perfect,
        "quiz_five_days" => i64::from(m.quiz_day_streak),
        _ => 0,
    }
}

async fn count_nofuck_msgs(
    conn: &mut PgConnection,
    chat_id: i64,
    user_id: i64,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> AppResult<i64> {
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*)::bigint \
         FROM messages \
         WHERE chat_id = $1 AND user_id = $2 \
           AND analytics_counted AND NOT migrated_history \
           AND forward_origin IS NULL AND sender_chat_id IS NULL \
           AND created_at >= $3 AND created_at < $4",
    )
    .bind(chat_id)
    .bind(user_id)
    .bind(from)
    .bind(to)
    .fetch_one(conn)
    .await?)
}

async fn load_progress_state(
    conn: &mut PgConnection,
    chat_id: i64,
    user_id: i64,
) -> AppResult<ActivityProgressState> {
    let row = sqlx::query_as::<
        _,
        (
            Option<DateTime<Utc>>,
            Option<NaiveDate>,
            Option<NaiveDate>,
            i32,
            i32,
            i16,
        ),
    >(
        "SELECT first_msg_at, synced_through_day, last_active_day, \
                active_days_total, capped_msg_total, comeback_post_pause_days \
         FROM user_chat_achievement_progress \
         WHERE chat_id = $1 AND user_id = $2",
    )
    .bind(chat_id)
    .bind(user_id)
    .fetch_optional(conn)
    .await?;

    Ok(match row {
        Some((first_msg_at, synced_through_day, last_active_day, active, capped, comeback)) => {
            ActivityProgressState {
                first_msg_at,
                synced_through_day,
                last_active_day,
                active_days_total: active,
                capped_msg_total: capped,
                comeback_post_pause_days: comeback,
            }
        }
        None => ActivityProgressState::default(),
    })
}

async fn save_progress_state(
    conn: &mut PgConnection,
    chat_id: i64,
    user_id: i64,
    state: &ActivityProgressState,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO user_chat_achievement_progress \
            (chat_id, user_id, first_msg_at, synced_through_day, last_active_day, \
             active_days_total, capped_msg_total, comeback_post_pause_days) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
         ON CONFLICT (chat_id, user_id) DO UPDATE SET \
            first_msg_at = EXCLUDED.first_msg_at, \
            synced_through_day = EXCLUDED.synced_through_day, \
            last_active_day = EXCLUDED.last_active_day, \
            active_days_total = EXCLUDED.active_days_total, \
            capped_msg_total = EXCLUDED.capped_msg_total, \
            comeback_post_pause_days = EXCLUDED.comeback_post_pause_days",
    )
    .bind(chat_id)
    .bind(user_id)
    .bind(state.first_msg_at)
    .bind(state.synced_through_day)
    .bind(state.last_active_day)
    .bind(state.active_days_total)
    .bind(state.capped_msg_total)
    .bind(state.comeback_post_pause_days)
    .execute(conn)
    .await?;
    Ok(())
}

async fn gather_metrics(
    conn: &mut PgConnection,
    chat_id: i64,
    user_id: i64,
    archive_texts: bool,
    effective: &ActivityProgressState,
) -> AppResult<UserMetrics> {
    let mut m = UserMetrics {
        active_days: effective.active_days_total,
        capped_msgs: effective.capped_msg_total,
        comeback_post_pause_days: effective.comeback_post_pause_days,
        veteran_days: effective
            .first_msg_at
            .map(|first| (Utc::now() - first).num_days().max(0))
            .unwrap_or(0),
        archive_texts,
        ..UserMetrics::default()
    };

    // #3: unique words capped at LIMIT 7000
    m.words = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*)::bigint FROM (\
            SELECT 1 FROM word_stats WHERE chat_id = $1 AND user_id = $2 LIMIT 7000\
         ) t",
    )
    .bind(chat_id)
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await?;

    // #4: 6 core media types from user_chat_counters
    let counters = sqlx::query_as::<_, (i64, i64, i64, i64, i64, i64)>(
        "SELECT photo_count, video_count, voice_count, \
                video_note_count, sticker_count, gif_count \
         FROM user_chat_counters WHERE chat_id = $1 AND user_id = $2",
    )
    .bind(chat_id)
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some((p, v, vc, vn, s, g)) = counters {
        m.multiformat_count = [p, v, vc, vn, s, g].iter().filter(|cnt| **cnt > 0).count() as i64;
    }

    // #7/#8/#9/#10: saved foreign quotes & authored quotes saved by others (single scan).
    let (q_saved, q_authors, q_days, f_items, f_savers): (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT COUNT(*) FILTER (WHERE spi.added_by_user_id = $2 \
                                   AND spi.author_user_id IS NOT NULL \
                                   AND spi.author_user_id <> $2)::bigint, \
                COUNT(DISTINCT spi.author_user_id) FILTER (WHERE spi.added_by_user_id = $2 \
                                                             AND spi.author_user_id IS NOT NULL \
                                                             AND spi.author_user_id <> $2)::bigint, \
                COUNT(DISTINCT (spi.created_at AT TIME ZONE 'UTC')::date) \
                      FILTER (WHERE spi.added_by_user_id = $2 \
                                AND spi.author_user_id IS NOT NULL \
                                AND spi.author_user_id <> $2)::bigint, \
                COUNT(*) FILTER (WHERE $3 \
                                   AND spi.author_user_id = $2 \
                                   AND spi.added_by_user_id IS NOT NULL \
                                   AND spi.added_by_user_id <> $2)::bigint, \
                COUNT(DISTINCT spi.added_by_user_id) FILTER (WHERE $3 \
                                                               AND spi.author_user_id = $2 \
                                                               AND spi.added_by_user_id IS NOT NULL \
                                                               AND spi.added_by_user_id <> $2)::bigint \
         FROM sticker_pack_items spi \
         JOIN sticker_packs sp ON sp.id = spi.pack_id \
         WHERE sp.chat_id = $1 \
           AND NOT sp.is_deleted \
           AND (spi.added_by_user_id = $2 OR ($3 AND spi.author_user_id = $2))",
    )
    .bind(chat_id)
    .bind(user_id)
    .bind(archive_texts)
    .fetch_one(&mut *conn)
    .await?;
    m.quotes_saved = q_saved;
    m.quotes_authors = q_authors;
    m.quotes_days = q_days;
    if archive_texts {
        m.fund_items = f_items;
        m.fund_savers = f_savers;
    }

    // #11/#12: daily games (revealed only)
    m.daily_wins = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*)::bigint FROM daily_game_rolls \
         WHERE chat_id = $1 AND winner_user_id = $2 AND revealed = TRUE",
    )
    .bind(chat_id)
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await?;

    m.daily_combo = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (\
            SELECT 1 FROM daily_game_rolls \
            WHERE chat_id = $1 AND winner_user_id = $2 AND revealed = TRUE \
            GROUP BY roll_date \
            HAVING COUNT(DISTINCT game_kind) >= 2\
         )",
    )
    .bind(chat_id)
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await?;

    // #13: first positive reaction (given or received)
    m.rep_any = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (\
            SELECT 1 FROM rep_ledger \
            WHERE chat_id = $1 AND delta > 0 AND (giver_id = $2 OR target_id = $2)\
         )",
    )
    .bind(chat_id)
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await?;

    // #14: positive reactions given to distinct targets across distinct UTC days
    let (rep_targets, rep_days): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(DISTINCT target_id)::bigint, \
                COUNT(DISTINCT (created_at AT TIME ZONE 'UTC')::date)::bigint \
         FROM rep_ledger \
         WHERE chat_id = $1 AND giver_id = $2 AND delta > 0",
    )
    .bind(chat_id)
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await?;
    m.rep_targets = rep_targets;
    m.rep_days = rep_days;

    // #15: positive reactions received from distinct active human givers (7+ active days)
    m.rep_favor_givers = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(DISTINCT r.giver_id)::bigint \
         FROM rep_ledger r \
         JOIN user_chat_achievement_progress p \
           ON p.chat_id = r.chat_id AND p.user_id = r.giver_id \
         LEFT JOIN users u ON u.user_id = r.giver_id \
         WHERE r.chat_id = $1 \
           AND r.target_id = $2 \
           AND r.delta > 0 \
           AND p.active_days_total >= 7 \
           AND COALESCE(u.is_bot, FALSE) = FALSE \
           AND r.giver_id > 0 \
           AND r.giver_id NOT IN ($3, $4, $5)",
    )
    .bind(chat_id)
    .bind(user_id)
    .bind(SYSTEM_UIDS[0])
    .bind(SYSTEM_UIDS[1])
    .bind(SYSTEM_UIDS[2])
    .fetch_one(&mut *conn)
    .await?;

    // #16: nofuck streak (live and previous broken window evaluated independently)
    let nf = sqlx::query_as::<
        _,
        (
            bool,
            Option<DateTime<Utc>>,
            Option<DateTime<Utc>>,
            Option<DateTime<Utc>>,
        ),
    >(
        "SELECT active, started_at, last_broken_started_at, last_broken_at \
         FROM nofuck_challenges WHERE chat_id = $1 AND user_id = $2",
    )
    .bind(chat_id)
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await?;

    if let Some((active, started_at, broken_start, broken_end)) = nf {
        let now = Utc::now();
        if active && let Some(start) = started_at {
            let secs = (now - start).num_seconds().max(0);
            let msgs = count_nofuck_msgs(conn, chat_id, user_id, start, now).await?;
            m.nofuck_best_secs = m.nofuck_best_secs.max(secs);
            m.nofuck_level = m.nofuck_level.max(nofuck_window_level(secs, msgs));
        }
        if let (Some(bs), Some(be)) = (broken_start, broken_end) {
            let secs = (be - bs).num_seconds().max(0);
            let msgs = count_nofuck_msgs(conn, chat_id, user_id, bs, be).await?;
            m.nofuck_best_secs = m.nofuck_best_secs.max(secs);
            m.nofuck_level = m.nofuck_level.max(nofuck_window_level(secs, msgs));
        }
    }

    // #17: clean speech streak from user_chat_daily_stats (90 UTC days)
    let daily_rows: Vec<(NaiveDate, i32, i32)> = sqlx::query_as(
        "SELECT day, msg_count, swear_count \
         FROM user_chat_daily_stats \
         WHERE chat_id = $1 AND user_id = $2 \
         ORDER BY day",
    )
    .bind(chat_id)
    .bind(user_id)
    .fetch_all(&mut *conn)
    .await?;
    m.clean_streak = max_clean_speech_streak(&daily_rows);

    // #18: first completed quiz run
    m.quiz_run = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (\
            SELECT 1 FROM quote_game_sessions \
            WHERE chat_id = $1 AND user_id = $2 AND finished_at IS NOT NULL\
         ) OR EXISTS (\
            SELECT 1 FROM quote_game_daily_scores \
            WHERE chat_id = $1 AND user_id = $2\
         )",
    )
    .bind(chat_id)
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await?;

    // #19: perfect daily round (total_count >= 5)
    m.quiz_perfect = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*)::bigint FROM quote_game_daily_scores \
         WHERE chat_id = $1 AND user_id = $2 \
           AND total_count >= 5 AND correct_count = total_count",
    )
    .bind(chat_id)
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await?;

    // #20: consecutive daily quiz dates by round_date
    let round_dates: Vec<NaiveDate> = sqlx::query_scalar(
        "SELECT DISTINCT round_date FROM quote_game_daily_scores \
         WHERE chat_id = $1 AND user_id = $2 ORDER BY round_date",
    )
    .bind(chat_id)
    .bind(user_id)
    .fetch_all(&mut *conn)
    .await?;
    m.quiz_day_streak = max_consecutive_dates(&round_dates);

    Ok(m)
}

async fn fold_activity_and_overlay(
    conn: &mut PgConnection,
    chat_id: i64,
    user_id: i64,
    persist: bool,
) -> AppResult<ActivityProgressState> {
    let mut state = load_progress_state(conn, chat_id, user_id).await?;
    let today = Utc::now().date_naive();
    let today_start_utc = Utc.from_utc_datetime(&today.and_hms_opt(0, 0, 0).expect("midnight"));
    let start_utc = match state.synced_through_day {
        Some(d) => Utc.from_utc_datetime(
            &(d + chrono::Duration::days(1))
                .and_hms_opt(0, 0, 0)
                .expect("midnight"),
        ),
        None => DateTime::<Utc>::UNIX_EPOCH,
    };

    let day_rows: Vec<(NaiveDate, i64, Option<DateTime<Utc>>)> = sqlx::query_as(
        "SELECT (created_at AT TIME ZONE 'UTC')::date AS day, \
                COUNT(*)::bigint AS msg_count, \
                MIN(created_at) AS first_msg \
         FROM messages \
         WHERE chat_id = $1 AND user_id = $2 \
           AND analytics_counted AND NOT migrated_history \
           AND forward_origin IS NULL AND sender_chat_id IS NULL \
           AND created_at >= $3 AND created_at < $4 \
         GROUP BY 1 \
         ORDER BY 1",
    )
    .bind(chat_id)
    .bind(user_id)
    .bind(start_utc)
    .bind(today_start_utc)
    .fetch_all(&mut *conn)
    .await?;

    let mut max_folded_day: Option<NaiveDate> = None;
    for (day, msg_count, first_msg) in day_rows {
        fold_daily_activity(&mut state, day, msg_count, first_msg);
        max_folded_day = Some(day);
    }

    if persist && max_folded_day.is_some() {
        save_progress_state(conn, chat_id, user_id, &state).await?;
    }

    let (today_msgs, today_first): (i64, Option<DateTime<Utc>>) = sqlx::query_as(
        "SELECT COUNT(*)::bigint, MIN(created_at) \
         FROM messages \
         WHERE chat_id = $1 AND user_id = $2 \
           AND analytics_counted AND NOT migrated_history \
           AND forward_origin IS NULL AND sender_chat_id IS NULL \
           AND created_at >= $3",
    )
    .bind(chat_id)
    .bind(user_id)
    .bind(today_start_utc)
    .fetch_one(&mut *conn)
    .await?;

    Ok(overlay_today_activity(
        &state,
        today,
        today_msgs,
        today_first,
    ))
}

async fn chat_exists(pool: &PgPool, chat_id: i64) -> AppResult<bool> {
    Ok(
        sqlx::query_scalar::<_, i64>("SELECT chat_id FROM chats WHERE chat_id = $1")
            .bind(chat_id)
            .fetch_optional(pool)
            .await?
            .is_some(),
    )
}

pub async fn sync_user_progress_only(pool: &PgPool, chat_id: i64, user_id: i64) -> AppResult<()> {
    let is_bot: bool = sqlx::query_scalar("SELECT is_bot FROM users WHERE user_id = $1")
        .bind(user_id)
        .fetch_optional(pool)
        .await?
        .unwrap_or(false);
    if is_system_or_bot_user(user_id, is_bot) || !chat_exists(pool, chat_id).await? {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    lock_user_achievements(&mut tx, chat_id, user_id).await?;
    fold_activity_and_overlay(&mut tx, chat_id, user_id, true).await?;
    tx.commit().await?;
    Ok(())
}

async fn insert_achieved_levels(
    conn: &mut PgConnection,
    chat_id: i64,
    user_id: i64,
    backfilled: bool,
    achieved: &[(&'static str, i16)],
) -> AppResult<Vec<(String, i16)>> {
    let mut inserted = Vec::new();
    for &(aid, max_lvl) in achieved {
        for level in 1..=max_lvl {
            let res = sqlx::query(
                "INSERT INTO chat_achievements \
                    (chat_id, user_id, achievement_id, level, unlocked_at, backfilled) \
                 VALUES ($1, $2, $3, $4, NOW(), $5) \
                 ON CONFLICT (chat_id, user_id, achievement_id, level) DO NOTHING",
            )
            .bind(chat_id)
            .bind(user_id)
            .bind(aid)
            .bind(level)
            .bind(backfilled)
            .execute(&mut *conn)
            .await?;
            if res.rows_affected() > 0 {
                inserted.push((aid.to_owned(), level));
            }
        }
    }
    Ok(inserted)
}

pub async fn sync_user(
    pool: &PgPool,
    chat_id: i64,
    user_id: i64,
    force_backfilled: bool,
) -> AppResult<SyncOutcome> {
    let is_bot: bool = sqlx::query_scalar("SELECT is_bot FROM users WHERE user_id = $1")
        .bind(user_id)
        .fetch_optional(pool)
        .await?
        .unwrap_or(false);
    if is_system_or_bot_user(user_id, is_bot) {
        return Ok(SyncOutcome::default());
    }

    let Some(archive_texts): Option<bool> =
        sqlx::query_scalar("SELECT archive_texts FROM chats WHERE chat_id = $1")
            .bind(chat_id)
            .fetch_optional(pool)
            .await?
    else {
        return Ok(SyncOutcome::default());
    };

    let backfill_done = is_backfill_completed(pool).await?;
    let backfilled = force_backfilled || !backfill_done;

    let mut tx = pool.begin().await?;
    lock_user_achievements(&mut tx, chat_id, user_id).await?;

    let effective = fold_activity_and_overlay(&mut tx, chat_id, user_id, true).await?;
    let metrics = gather_metrics(&mut tx, chat_id, user_id, archive_texts, &effective).await?;
    let achieved = achieved_levels(&metrics);
    let newly_unlocked =
        insert_achieved_levels(&mut tx, chat_id, user_id, backfilled, &achieved).await?;
    tx.commit().await?;

    Ok(SyncOutcome { newly_unlocked })
}

pub async fn load_user_unlocked_badges(
    pool: &PgPool,
    chat_id: i64,
    user_id: i64,
) -> AppResult<Vec<UnlockedBadgeSummary>> {
    let rows: Vec<(String, i16, DateTime<Utc>, bool)> = sqlx::query_as(
        "SELECT achievement_id, level, unlocked_at, backfilled \
         FROM chat_achievements \
         WHERE chat_id = $1 AND user_id = $2 \
         ORDER BY unlocked_at ASC",
    )
    .bind(chat_id)
    .bind(user_id)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .filter_map(|(aid, level, unlocked_at, backfilled)| {
            find_tier(&aid, level).map(|(_, tier)| UnlockedBadgeSummary {
                achievement_id: aid,
                level,
                rarity: tier.rarity,
                unlocked_at,
                backfilled,
            })
        })
        .collect())
}

type ChatRarityMap = HashMap<(String, i16), f32>;

static CHAT_RARITY_CACHE: LazyLock<Cache<i64, Arc<ChatRarityMap>>> = LazyLock::new(|| {
    Cache::builder()
        .time_to_live(Duration::from_secs(RARITY_CACHE_TTL_SECS))
        .max_capacity(4096)
        .build()
});

pub async fn get_chat_rarity_map(pool: &PgPool, chat_id: i64) -> AppResult<Arc<ChatRarityMap>> {
    if let Some(hit) = CHAT_RARITY_CACHE.get(&chat_id).await {
        return Ok(hit);
    }

    let denominator: i64 = sqlx::query_scalar(
        "SELECT GREATEST(COUNT(*)::bigint, 1) \
         FROM user_chat_achievement_progress WHERE chat_id = $1",
    )
    .bind(chat_id)
    .fetch_one(pool)
    .await?;

    let rows: Vec<(String, i16, i64)> = sqlx::query_as(
        "SELECT achievement_id, level, COUNT(*)::bigint \
         FROM chat_achievements \
         WHERE chat_id = $1 \
         GROUP BY achievement_id, level",
    )
    .bind(chat_id)
    .fetch_all(pool)
    .await?;

    let mut map = HashMap::with_capacity(rows.len());
    for (aid, level, count) in rows {
        let pct = ((count as f32 / denominator as f32) * 100.0).min(100.0);
        map.insert((aid, level), pct);
    }
    let arc = Arc::new(map);
    CHAT_RARITY_CACHE.insert(chat_id, Arc::clone(&arc)).await;
    Ok(arc)
}

pub async fn build_user_showcase(
    pool: &PgPool,
    chat_id: i64,
    user_id: i64,
) -> AppResult<UserAchievementsShowcase> {
    let mut conn = pool.acquire().await?;
    let archive_texts: bool =
        sqlx::query_scalar("SELECT archive_texts FROM chats WHERE chat_id = $1")
            .bind(chat_id)
            .fetch_optional(&mut *conn)
            .await?
            .unwrap_or(false);

    let effective = fold_activity_and_overlay(&mut conn, chat_id, user_id, false).await?;
    let metrics = gather_metrics(&mut conn, chat_id, user_id, archive_texts, &effective).await?;
    drop(conn);

    let badges = load_user_unlocked_badges(pool, chat_id, user_id).await?;
    let mut best_by_id: HashMap<&str, (i16, DateTime<Utc>, bool)> = HashMap::new();
    for b in &badges {
        best_by_id
            .entry(b.achievement_id.as_str())
            .and_modify(|(lvl, at, bf)| {
                if b.level > *lvl {
                    *lvl = b.level;
                    *at = b.unlocked_at;
                    *bf = b.backfilled;
                }
            })
            .or_insert((b.level, b.unlocked_at, b.backfilled));
    }

    let rarity_map = get_chat_rarity_map(pool, chat_id).await?;
    let muted = is_achievement_muted(pool, chat_id, user_id).await?;
    let delivery = get_achievement_delivery(pool, chat_id).await?;
    let backfill_completed = is_backfill_completed(pool).await?;

    let mut items = Vec::with_capacity(ACHIEVEMENTS.len());
    let mut unlocked_unique = 0usize;

    for def in ACHIEVEMENTS {
        let (unlocked_level, unlocked_at, backfilled) = match best_by_id.get(def.id) {
            Some(&(lvl, at, bf)) => (lvl, Some(at), bf),
            None => (0i16, None, false),
        };
        if unlocked_level > 0 {
            unlocked_unique += 1;
        }

        let next_tier = def.tiers.iter().find(|t| t.level > unlocked_level);
        let next_level = next_tier.map(|t| t.level);
        let target_value = next_tier.map(|t| t.threshold);
        let rarity = if unlocked_level > 0 {
            find_tier(def.id, unlocked_level)
                .map(|(_, t)| t.rarity)
                .unwrap_or(AchievementRarity::Common)
        } else {
            def.tiers
                .first()
                .map(|t| t.rarity)
                .unwrap_or(AchievementRarity::Common)
        };
        let chat_percent = rarity_map
            .get(&(def.id.to_owned(), unlocked_level.max(1)))
            .copied();

        let (ach_id, emoji, title, description, current_value, target_value) =
            if def.is_secret && unlocked_level == 0 {
                (
                    "secret",
                    "🔒",
                    "Секретное достижение",
                    "Условие откроется после получения",
                    0i64,
                    None,
                )
            } else {
                (
                    def.id,
                    def.emoji,
                    def.title,
                    def.description,
                    primary_metric(def.id, &metrics),
                    target_value,
                )
            };

        items.push(AchievementProgressSnapshot {
            achievement_id: ach_id,
            group: def.group,
            emoji,
            title,
            description,
            is_secret: def.is_secret,
            unlocked_level,
            next_level,
            current_value,
            target_value,
            rarity,
            chat_percent,
            unlocked_at,
            backfilled,
        });
    }

    Ok(UserAchievementsShowcase {
        unlocked_unique,
        total_catalog: ACHIEVEMENTS.len(),
        badges,
        items,
        muted,
        delivery,
        backfill_completed,
    })
}

fn eligible_pairs(rare_only: bool) -> (Vec<&'static str>, Vec<i16>) {
    let mut ids = Vec::new();
    let mut lvls = Vec::new();
    for def in ACHIEVEMENTS {
        for tier in def.tiers {
            let ok = if rare_only {
                tier.rarity.is_rare_post_eligible()
            } else {
                tier.rarity.is_summary_eligible()
            };
            if ok {
                ids.push(def.id);
                lvls.push(tier.level);
            }
        }
    }
    (ids, lvls)
}

pub async fn list_pending_summary_announcements(
    pool: &PgPool,
    chat_id: i64,
) -> AppResult<Vec<PendingAnnouncement>> {
    if !is_backfill_completed(pool).await? {
        return Ok(Vec::new());
    }
    let (ids, lvls) = eligible_pairs(false);
    if ids.is_empty() {
        return Ok(Vec::new());
    }

    let rows: Vec<(i64, String, String, i16)> = sqlx::query_as(
        "SELECT ca.user_id, \
                COALESCE(NULLIF(TRIM(CONCAT_WS(' ', u.first_name, u.last_name)), ''), NULLIF(u.username, ''), 'участник') AS display_name, \
                ca.achievement_id, ca.level \
         FROM chat_achievements ca \
         JOIN chats c ON c.chat_id = ca.chat_id \
         LEFT JOIN users u ON u.user_id = ca.user_id \
         WHERE ca.chat_id = $1 \
           AND c.achievement_delivery = 'summary' \
           AND NOT ca.backfilled \
           AND ca.notified_at IS NULL \
           AND ca.unlocked_at > NOW() - ($2::bigint * interval '1 hour') \
           AND (ca.achievement_id, ca.level) IN (SELECT * FROM UNNEST($3::text[], $4::int2[])) \
           AND NOT EXISTS (\
               SELECT 1 FROM chat_achievement_mutes m \
               WHERE m.chat_id = ca.chat_id AND m.user_id = ca.user_id\
           ) \
         ORDER BY ca.unlocked_at ASC",
    )
        .bind(chat_id)
        .bind(SUMMARY_WINDOW_HOURS)
        .bind(&ids)
        .bind(&lvls)
        .fetch_all(pool)
        .await?;

    Ok(rows
        .into_iter()
        .filter_map(|(user_id, display_name, aid, level)| {
            find_tier(&aid, level).map(|(def, tier)| PendingAnnouncement {
                user_id,
                display_name,
                achievement_id: aid,
                level,
                rarity: tier.rarity,
                is_secret: def.is_secret,
            })
        })
        .collect())
}

pub async fn list_pending_rare_chats(pool: &PgPool) -> AppResult<Vec<i64>> {
    if !is_backfill_completed(pool).await? {
        return Ok(Vec::new());
    }
    let (ids, lvls) = eligible_pairs(true);
    if ids.is_empty() {
        return Ok(Vec::new());
    }

    Ok(sqlx::query_scalar(
        "SELECT DISTINCT ca.chat_id \
         FROM chat_achievements ca \
         JOIN chats c ON c.chat_id = ca.chat_id \
         WHERE c.achievement_delivery = 'rare' \
           AND NOT ca.backfilled \
           AND ca.notified_at IS NULL \
           AND ca.unlocked_at > NOW() - ($1::bigint * interval '1 hour') \
           AND (ca.achievement_id, ca.level) IN (SELECT * FROM UNNEST($2::text[], $3::int2[])) \
           AND NOT EXISTS (\
               SELECT 1 FROM chat_achievement_mutes m \
               WHERE m.chat_id = ca.chat_id AND m.user_id = ca.user_id\
           ) \
           AND NOT EXISTS (\
               SELECT 1 FROM chat_achievements n \
               WHERE n.chat_id = ca.chat_id \
                 AND NOT n.backfilled \
                 AND n.notified_at > NOW() - ($4::bigint * interval '1 hour') \
                 AND (n.achievement_id, n.level) IN (SELECT * FROM UNNEST($2::text[], $3::int2[]))\
           ) \
         ORDER BY 1",
    )
    .bind(SUMMARY_WINDOW_HOURS)
    .bind(&ids)
    .bind(&lvls)
    .bind(RARE_POST_COOLDOWN_HOURS)
    .fetch_all(pool)
    .await?)
}

pub async fn list_pending_rare_announcement(
    pool: &PgPool,
    chat_id: i64,
) -> AppResult<Option<PendingAnnouncement>> {
    if !is_backfill_completed(pool).await? {
        return Ok(None);
    }
    let (ids, lvls) = eligible_pairs(true);
    if ids.is_empty() {
        return Ok(None);
    }

    let rows: Vec<(i64, String, String, i16)> = sqlx::query_as(
        "SELECT ca.user_id, \
                COALESCE(NULLIF(TRIM(CONCAT_WS(' ', u.first_name, u.last_name)), ''), NULLIF(u.username, ''), 'участник') AS display_name, \
                ca.achievement_id, ca.level \
         FROM chat_achievements ca \
         JOIN chats c ON c.chat_id = ca.chat_id \
         LEFT JOIN users u ON u.user_id = ca.user_id \
         WHERE ca.chat_id = $1 \
           AND c.achievement_delivery = 'rare' \
           AND NOT ca.backfilled \
           AND ca.notified_at IS NULL \
           AND ca.unlocked_at > NOW() - ($2::bigint * interval '1 hour') \
           AND (ca.achievement_id, ca.level) IN (SELECT * FROM UNNEST($3::text[], $4::int2[])) \
           AND NOT EXISTS (\
               SELECT 1 FROM chat_achievement_mutes m \
               WHERE m.chat_id = ca.chat_id AND m.user_id = ca.user_id\
           ) \
           AND NOT EXISTS (\
               SELECT 1 FROM chat_achievements n \
               WHERE n.chat_id = ca.chat_id \
                 AND NOT n.backfilled \
                 AND n.notified_at > NOW() - ($5::bigint * interval '1 hour') \
                 AND (n.achievement_id, n.level) IN (SELECT * FROM UNNEST($3::text[], $4::int2[]))\
           ) \
         ORDER BY ca.unlocked_at ASC",
    )
        .bind(chat_id)
        .bind(SUMMARY_WINDOW_HOURS)
        .bind(&ids)
        .bind(&lvls)
        .bind(RARE_POST_COOLDOWN_HOURS)
        .fetch_all(pool)
        .await?;

    let mut best: Option<PendingAnnouncement> = None;
    for (user_id, display_name, aid, level) in rows {
        let Some((def, tier)) = find_tier(&aid, level) else {
            continue;
        };
        let replace = match &best {
            None => true,
            Some(cur) => (tier.rarity, level) > (cur.rarity, cur.level),
        };
        if replace {
            best = Some(PendingAnnouncement {
                user_id,
                display_name,
                achievement_id: aid,
                level,
                rarity: tier.rarity,
                is_secret: def.is_secret,
            });
        }
    }
    Ok(best)
}

pub async fn mark_achievements_notified(
    pool: &PgPool,
    chat_id: i64,
    items: &[(i64, String, i16)],
) -> AppResult<u64> {
    if items.is_empty() {
        return Ok(0);
    }
    let user_ids: Vec<i64> = items.iter().map(|(uid, _, _)| *uid).collect();
    let aids: Vec<String> = items.iter().map(|(_, aid, _)| aid.clone()).collect();
    let lvls: Vec<i16> = items.iter().map(|(_, _, lvl)| *lvl).collect();

    let res = sqlx::query(
        "UPDATE chat_achievements \
         SET notified_at = NOW() \
         WHERE chat_id = $1 \
           AND notified_at IS NULL \
           AND (user_id, achievement_id, level) IN \
               (SELECT * FROM UNNEST($2::bigint[], $3::text[], $4::int2[]))",
    )
    .bind(chat_id)
    .bind(&user_ids)
    .bind(&aids)
    .bind(&lvls)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn list_recently_active_pairs(
    pool: &PgPool,
    since_hours: i64,
    after_chat_id: i64,
    after_user_id: i64,
    limit: i64,
) -> AppResult<Vec<(i64, i64)>> {
    let since = Utc::now() - chrono::Duration::hours(since_hours);
    Ok(sqlx::query_as::<_, (i64, i64)>(
        "SELECT m.chat_id, m.user_id \
         FROM messages m \
         LEFT JOIN users u ON u.user_id = m.user_id \
         WHERE m.chat_id < 0 \
           AND m.created_at >= $1 \
           AND (m.chat_id, m.user_id) > ($2, $3) \
           AND m.analytics_counted \
           AND NOT m.migrated_history \
           AND m.forward_origin IS NULL \
           AND m.sender_chat_id IS NULL \
           AND m.user_id IS NOT NULL \
           AND m.user_id > 0 \
           AND m.user_id NOT IN ($4, $5, $6) \
           AND COALESCE(u.is_bot, FALSE) = FALSE \
         GROUP BY m.chat_id, m.user_id \
         ORDER BY m.chat_id ASC, m.user_id ASC \
         LIMIT $7",
    )
    .bind(since)
    .bind(after_chat_id)
    .bind(after_user_id)
    .bind(SYSTEM_UIDS[0])
    .bind(SYSTEM_UIDS[1])
    .bind(SYSTEM_UIDS[2])
    .bind(limit)
    .fetch_all(pool)
    .await?)
}

async fn backfill_human_user_batch(
    pool: &PgPool,
    chat_id: i64,
    last_uid: i64,
) -> AppResult<Vec<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT t.user_id \
         FROM (\
            SELECT user_id FROM messages \
            WHERE chat_id = $1 AND user_id > $2 AND user_id IS NOT NULL \
            UNION \
            SELECT user_id FROM chat_members \
            WHERE chat_id = $1 AND user_id > $2\
         ) t \
         LEFT JOIN users u ON u.user_id = t.user_id \
         WHERE t.user_id > 0 \
           AND COALESCE(u.is_bot, FALSE) = FALSE \
           AND t.user_id NOT IN ($3, $4, $5) \
         ORDER BY t.user_id ASC \
         LIMIT $6",
    )
    .bind(chat_id)
    .bind(last_uid)
    .bind(SYSTEM_UIDS[0])
    .bind(SYSTEM_UIDS[1])
    .bind(SYSTEM_UIDS[2])
    .bind(BACKFILL_USERS_PER_BATCH)
    .fetch_all(pool)
    .await?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackfillChatOutcome {
    Completed { processed_users: u64 },
    Cancelled,
}

#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackfillHookPoint {
    BeforeQuoteAuthorUpdate { chat_id: i64, author_uid: i64 },
    BeforePass1User { chat_id: i64, user_id: i64 },
    BetweenPasses { chat_id: i64 },
    BeforePass2User { chat_id: i64, user_id: i64 },
    BeforeCursorSave { chat_id: i64, processed_users: u64 },
}

async fn session_holds_backfill_lock(conn: &mut PgConnection) -> AppResult<bool> {
    let holds: bool = sqlx::query_scalar(
        "SELECT EXISTS ( \
            SELECT 1 \
            FROM pg_locks \
            WHERE locktype = 'advisory' \
              AND granted \
              AND pid = pg_backend_pid() \
              AND objsubid = 1 \
              AND ((classid::bigint << 32) | (objid::bigint & 4294967295)) = $1 \
        )",
    )
    .bind(ACHIEVEMENTS_BACKFILL_LOCK_KEY)
    .fetch_one(conn)
    .await?;
    Ok(holds)
}

#[doc(hidden)]
pub async fn init_backfill_progress_fenced(
    conn: &mut PgConnection,
    cursor: i64,
    fingerprint: &str,
) -> AppResult<()> {
    if !session_holds_backfill_lock(conn).await? {
        return Err(AppError::from(anyhow::anyhow!(
            "achievements backfill advisory lock lost before init"
        )));
    }
    let res = sqlx::query(
        "INSERT INTO backfill_progress \
            (task_name, last_chat_id, last_message_id, processed_rows, fingerprint, completed, updated_at) \
         SELECT $1, $2, 0, 0, $3, FALSE, NOW() \
         WHERE EXISTS ( \
            SELECT 1 \
            FROM pg_locks \
            WHERE locktype = 'advisory' \
              AND granted \
              AND pid = pg_backend_pid() \
              AND objsubid = 1 \
              AND ((classid::bigint << 32) | (objid::bigint & 4294967295)) = $4 \
         ) \
         ON CONFLICT (task_name) DO UPDATE SET \
            last_chat_id = EXCLUDED.last_chat_id, \
            last_message_id = 0, \
            fingerprint = EXCLUDED.fingerprint, \
            completed = FALSE, \
            processed_rows = CASE \
                WHEN backfill_progress.fingerprint IS DISTINCT FROM EXCLUDED.fingerprint THEN 0 \
                ELSE backfill_progress.processed_rows \
            END, \
            updated_at = NOW()",
    )
    .bind(ACHIEVEMENTS_BACKFILL_TASK)
    .bind(cursor)
    .bind(fingerprint)
    .bind(ACHIEVEMENTS_BACKFILL_LOCK_KEY)
    .execute(&mut *conn)
    .await?;
    if res.rows_affected() == 0 {
        return Err(AppError::from(anyhow::anyhow!(
            "achievements backfill advisory lock lost before init"
        )));
    }
    Ok(())
}

#[doc(hidden)]
pub async fn advance_backfill_cursor_fenced(
    conn: &mut PgConnection,
    chat_id: i64,
    processed_users: u64,
) -> AppResult<()> {
    let res = sqlx::query(
        "UPDATE backfill_progress \
         SET last_chat_id = $2, \
             processed_rows = processed_rows + $3, \
             updated_at = NOW() \
         WHERE task_name = $1 \
           AND EXISTS ( \
                SELECT 1 \
                FROM pg_locks \
                WHERE locktype = 'advisory' \
                  AND granted \
                  AND pid = pg_backend_pid() \
                  AND objsubid = 1 \
                  AND ((classid::bigint << 32) | (objid::bigint & 4294967295)) = $4 \
           )",
    )
    .bind(ACHIEVEMENTS_BACKFILL_TASK)
    .bind(chat_id)
    .bind(processed_users as i64)
    .bind(ACHIEVEMENTS_BACKFILL_LOCK_KEY)
    .execute(&mut *conn)
    .await?;
    if res.rows_affected() == 0 {
        return Err(AppError::from(anyhow::anyhow!(
            "achievements backfill advisory lock lost before cursor update"
        )));
    }
    Ok(())
}

#[doc(hidden)]
pub async fn complete_backfill_progress_fenced(conn: &mut PgConnection) -> AppResult<()> {
    let res = sqlx::query(
        "UPDATE backfill_progress \
         SET completed = TRUE, updated_at = NOW() \
         WHERE task_name = $1 \
           AND EXISTS ( \
                SELECT 1 \
                FROM pg_locks \
                WHERE locktype = 'advisory' \
                  AND granted \
                  AND pid = pg_backend_pid() \
                  AND objsubid = 1 \
                  AND ((classid::bigint << 32) | (objid::bigint & 4294967295)) = $2 \
           )",
    )
    .bind(ACHIEVEMENTS_BACKFILL_TASK)
    .bind(ACHIEVEMENTS_BACKFILL_LOCK_KEY)
    .execute(&mut *conn)
    .await?;
    if res.rows_affected() == 0 {
        return Err(AppError::from(anyhow::anyhow!(
            "achievements backfill advisory lock lost before completion"
        )));
    }
    Ok(())
}

/// Two-pass per-chat backfill: locks quote author updates against `/forget_me`, folds activity
/// progress for ALL users first (so `#15 rep_favorite` never undercounts higher-UID givers),
/// then evaluates and grants all 20 achievements with `backfilled = TRUE`.
pub async fn backfill_chat_achievements(
    pool: &PgPool,
    chat_id: i64,
    shutdown: Option<&CancellationToken>,
) -> AppResult<BackfillChatOutcome> {
    backfill_chat_achievements_with_hook(pool, chat_id, shutdown, |_| async { Ok(()) }).await
}

#[doc(hidden)]
pub async fn backfill_chat_achievements_with_hook<F, Fut>(
    pool: &PgPool,
    chat_id: i64,
    shutdown: Option<&CancellationToken>,
    mut on_hook: F,
) -> AppResult<BackfillChatOutcome>
where
    F: FnMut(BackfillHookPoint) -> Fut,
    Fut: std::future::Future<Output = AppResult<()>>,
{
    let Some(archive_texts): Option<bool> =
        sqlx::query_scalar("SELECT archive_texts FROM chats WHERE chat_id = $1")
            .bind(chat_id)
            .fetch_optional(pool)
            .await?
    else {
        return Ok(BackfillChatOutcome::Completed { processed_users: 0 });
    };

    if archive_texts {
        let candidates: Vec<i64> = sqlx::query_scalar(
            "SELECT DISTINCT src.user_id \
             FROM sticker_pack_items spi \
             JOIN messages src \
               ON src.chat_id = spi.source_chat_id AND src.message_id = spi.source_message_id \
             LEFT JOIN users u ON u.user_id = src.user_id \
             WHERE spi.author_user_id IS NULL \
               AND spi.source_chat_id = $1 \
               AND spi.source_message_id IS NOT NULL \
               AND NOT src.text_redacted \
               AND src.forward_origin IS NULL \
               AND src.sender_chat_id IS NULL \
               AND src.user_id IS NOT NULL \
               AND src.user_id > 0 \
               AND src.user_id NOT IN ($2, $3, $4) \
               AND COALESCE(u.is_bot, FALSE) = FALSE",
        )
        .bind(chat_id)
        .bind(SYSTEM_UIDS[0])
        .bind(SYSTEM_UIDS[1])
        .bind(SYSTEM_UIDS[2])
        .fetch_all(pool)
        .await?;

        for author_uid in candidates {
            if shutdown.is_some_and(CancellationToken::is_cancelled) {
                return Ok(BackfillChatOutcome::Cancelled);
            }
            if let Err(err) = on_hook(BackfillHookPoint::BeforeQuoteAuthorUpdate {
                chat_id,
                author_uid,
            })
            .await
            {
                if !chat_exists(pool, chat_id).await? {
                    return Ok(BackfillChatOutcome::Completed { processed_users: 0 });
                }
                return Err(err);
            }
            if shutdown.is_some_and(CancellationToken::is_cancelled) {
                return Ok(BackfillChatOutcome::Cancelled);
            }
            if let Err(err) = crate::db::stats::with_pg_retry(|| async {
                let mut tx = pool.begin().await?;
                lock_user_achievements(&mut tx, chat_id, author_uid).await?;
                sqlx::query(
                    "UPDATE sticker_pack_items spi \
                     SET author_user_id = src.user_id \
                     FROM messages src \
                     LEFT JOIN users u ON u.user_id = src.user_id \
                     WHERE spi.author_user_id IS NULL \
                       AND spi.source_chat_id = $1 \
                       AND spi.source_message_id IS NOT NULL \
                       AND src.chat_id = spi.source_chat_id \
                       AND src.message_id = spi.source_message_id \
                       AND src.user_id = $2 \
                       AND NOT src.text_redacted \
                       AND src.forward_origin IS NULL \
                       AND src.sender_chat_id IS NULL \
                       AND COALESCE(u.is_bot, FALSE) = FALSE \
                       AND EXISTS (SELECT 1 FROM chats WHERE chat_id = $1 AND archive_texts = TRUE)",
                )
                .bind(chat_id)
                .bind(author_uid)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                Ok::<(), AppError>(())
            })
            .await
            {
                if !chat_exists(pool, chat_id).await? {
                    return Ok(BackfillChatOutcome::Completed { processed_users: 0 });
                }
                warn!(chat_id, author_uid, error = %err, "sticker_pack_items author backfill failed");
                return Err(err);
            }
        }
    }

    // Pass 1: fold and persist activity progress for all human users.
    let mut last_uid: i64 = i64::MIN;
    loop {
        if shutdown.is_some_and(CancellationToken::is_cancelled) {
            return Ok(BackfillChatOutcome::Cancelled);
        }
        if !chat_exists(pool, chat_id).await? {
            return Ok(BackfillChatOutcome::Completed { processed_users: 0 });
        }
        let batch = backfill_human_user_batch(pool, chat_id, last_uid).await?;
        let Some(&last) = batch.last() else {
            break;
        };
        for uid in batch {
            if shutdown.is_some_and(CancellationToken::is_cancelled) {
                return Ok(BackfillChatOutcome::Cancelled);
            }
            if let Err(err) = on_hook(BackfillHookPoint::BeforePass1User {
                chat_id,
                user_id: uid,
            })
            .await
            {
                if !chat_exists(pool, chat_id).await? {
                    return Ok(BackfillChatOutcome::Completed { processed_users: 0 });
                }
                return Err(err);
            }
            if !chat_exists(pool, chat_id).await? {
                return Ok(BackfillChatOutcome::Completed { processed_users: 0 });
            }
            if shutdown.is_some_and(CancellationToken::is_cancelled) {
                return Ok(BackfillChatOutcome::Cancelled);
            }
            if let Err(err) =
                crate::db::stats::with_pg_retry(|| sync_user_progress_only(pool, chat_id, uid))
                    .await
            {
                if !chat_exists(pool, chat_id).await? {
                    return Ok(BackfillChatOutcome::Completed { processed_users: 0 });
                }
                warn!(chat_id, user_id = uid, error = %err, "backfill pass 1 failed for user");
                return Err(err);
            }
        }
        tokio::task::yield_now().await;
        last_uid = last;
    }

    if let Err(err) = on_hook(BackfillHookPoint::BetweenPasses { chat_id }).await {
        if !chat_exists(pool, chat_id).await? {
            return Ok(BackfillChatOutcome::Completed { processed_users: 0 });
        }
        return Err(err);
    }
    if !chat_exists(pool, chat_id).await? {
        return Ok(BackfillChatOutcome::Completed { processed_users: 0 });
    }
    if shutdown.is_some_and(CancellationToken::is_cancelled) {
        return Ok(BackfillChatOutcome::Cancelled);
    }

    // Pass 2: evaluate and grant achievements with complete giver progress.
    let mut last_uid: i64 = i64::MIN;
    let mut chat_processed: u64 = 0;
    loop {
        if shutdown.is_some_and(CancellationToken::is_cancelled) {
            return Ok(BackfillChatOutcome::Cancelled);
        }
        if !chat_exists(pool, chat_id).await? {
            return Ok(BackfillChatOutcome::Completed {
                processed_users: chat_processed,
            });
        }
        let batch = backfill_human_user_batch(pool, chat_id, last_uid).await?;
        let Some(&last) = batch.last() else {
            break;
        };
        for uid in batch {
            if shutdown.is_some_and(CancellationToken::is_cancelled) {
                return Ok(BackfillChatOutcome::Cancelled);
            }
            if let Err(err) = on_hook(BackfillHookPoint::BeforePass2User {
                chat_id,
                user_id: uid,
            })
            .await
            {
                if !chat_exists(pool, chat_id).await? {
                    return Ok(BackfillChatOutcome::Completed {
                        processed_users: chat_processed,
                    });
                }
                return Err(err);
            }
            if !chat_exists(pool, chat_id).await? {
                return Ok(BackfillChatOutcome::Completed {
                    processed_users: chat_processed,
                });
            }
            if shutdown.is_some_and(CancellationToken::is_cancelled) {
                return Ok(BackfillChatOutcome::Cancelled);
            }
            match crate::db::stats::with_pg_retry(|| sync_user(pool, chat_id, uid, true)).await {
                Ok(_) => chat_processed += 1,
                Err(err) => {
                    if !chat_exists(pool, chat_id).await? {
                        return Ok(BackfillChatOutcome::Completed {
                            processed_users: chat_processed,
                        });
                    }
                    warn!(chat_id, user_id = uid, error = %err, "backfill pass 2 failed for user");
                    return Err(err);
                }
            }
        }
        tokio::task::yield_now().await;
        last_uid = last;
    }

    Ok(BackfillChatOutcome::Completed {
        processed_users: chat_processed,
    })
}

fn shutdown_cancelled(shutdown: &Option<CancellationToken>) -> bool {
    shutdown
        .as_ref()
        .is_some_and(CancellationToken::is_cancelled)
}

pub async fn run_achievements_backfill(
    pool: &PgPool,
    shutdown: Option<CancellationToken>,
) -> AppResult<u64> {
    run_achievements_backfill_with_hook(pool, shutdown, |_| async { Ok(()) }).await
}

#[doc(hidden)]
pub async fn run_achievements_backfill_with_hook<F, Fut>(
    pool: &PgPool,
    shutdown: Option<CancellationToken>,
    on_hook: F,
) -> AppResult<u64>
where
    F: FnMut(BackfillHookPoint) -> Fut,
    Fut: std::future::Future<Output = AppResult<()>>,
{
    let mut guard = AdvisoryLockGuard::new(pool, ACHIEVEMENTS_BACKFILL_LOCK_KEY).await?;
    if !guard.try_lock().await? {
        return Ok(0);
    }
    let result =
        run_achievements_backfill_locked(pool, guard.connection(), shutdown, on_hook).await;
    guard.unlock().await;
    result
}

async fn run_achievements_backfill_locked<F, Fut>(
    pool: &PgPool,
    conn: &mut PgConnection,
    shutdown: Option<CancellationToken>,
    mut on_hook: F,
) -> AppResult<u64>
where
    F: FnMut(BackfillHookPoint) -> Fut,
    Fut: std::future::Future<Output = AppResult<()>>,
{
    let row = sqlx::query_as::<_, (i64, Option<String>, bool)>(
        "SELECT last_chat_id, fingerprint, completed \
         FROM backfill_progress WHERE task_name = $1",
    )
    .bind(ACHIEVEMENTS_BACKFILL_TASK)
    .fetch_optional(&mut *conn)
    .await?;

    let mut cursor: i64 = match row {
        Some((_, Some(fp), true)) if fp == ACHIEVEMENTS_BACKFILL_FINGERPRINT => return Ok(0),
        Some((last_chat_id, Some(fp), false)) if fp == ACHIEVEMENTS_BACKFILL_FINGERPRINT => {
            last_chat_id
        }
        _ => i64::MIN,
    };

    init_backfill_progress_fenced(conn, cursor, ACHIEVEMENTS_BACKFILL_FINGERPRINT).await?;

    let started_at: DateTime<Utc> = sqlx::query_scalar("SELECT NOW()")
        .fetch_one(&mut *conn)
        .await?;

    info!(
        task = ACHIEVEMENTS_BACKFILL_TASK,
        cursor, "achievements backfill started"
    );

    let mut total = 0u64;
    loop {
        if shutdown_cancelled(&shutdown) {
            return Ok(total);
        }

        let next_chat: Option<i64> = sqlx::query_scalar(
            "SELECT chat_id FROM chats WHERE chat_id > $1 AND chat_id < 0 ORDER BY chat_id ASC LIMIT 1",
        )
        .bind(cursor)
        .fetch_optional(&mut *conn)
        .await?;

        let Some(chat_id) = next_chat else {
            let migrated_chats: Vec<i64> = sqlx::query_scalar(
                "SELECT DISTINCT c.chat_id \
                 FROM chat_migrations cm \
                 JOIN chats c ON c.chat_id = cm.new_chat_id \
                 WHERE cm.migrated_at >= $1 AND c.chat_id < 0 \
                 ORDER BY c.chat_id ASC",
            )
            .bind(started_at)
            .fetch_all(&mut *conn)
            .await?;

            for migrated_chat_id in migrated_chats {
                if shutdown_cancelled(&shutdown) {
                    return Ok(total);
                }
                match backfill_chat_achievements_with_hook(
                    pool,
                    migrated_chat_id,
                    shutdown.as_ref(),
                    &mut on_hook,
                )
                .await?
                {
                    BackfillChatOutcome::Cancelled => return Ok(total),
                    BackfillChatOutcome::Completed { processed_users } => {
                        total += processed_users;
                    }
                }
            }

            complete_backfill_progress_fenced(conn).await?;
            info!(
                task = ACHIEVEMENTS_BACKFILL_TASK,
                total, "achievements backfill completed"
            );
            return Ok(total);
        };

        match backfill_chat_achievements_with_hook(pool, chat_id, shutdown.as_ref(), &mut on_hook)
            .await?
        {
            BackfillChatOutcome::Cancelled => return Ok(total),
            BackfillChatOutcome::Completed { processed_users } => {
                on_hook(BackfillHookPoint::BeforeCursorSave {
                    chat_id,
                    processed_users,
                })
                .await?;
                if shutdown_cancelled(&shutdown) {
                    return Ok(total);
                }
                advance_backfill_cursor_fenced(conn, chat_id, processed_users).await?;
                total += processed_users;
                cursor = chat_id;
            }
        }
    }
}
