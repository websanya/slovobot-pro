use rand::RngExt;
use sqlx::{FromRow, PgPool};

use crate::error::AppResult;

#[derive(Debug, Clone, FromRow)]
pub struct MediaPoolItem {
    pub id: i64,
    pub pool_kind: String,
    pub file_unique_id: String,
    pub file_id: String,
    pub status: String,
    pub usage_count: i64,
    pub score: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaVoteOutcome {
    pub media_id: i64,
    pub pool_kind: String,
    pub new_status: String,
    pub score: i32,
}

pub async fn index_media(
    pool: &PgPool,
    pool_kind: &str,
    file_unique_id: &str,
    file_id: &str,
    source_chat_id: i64,
    added_by_user_id: Option<i64>,
) -> AppResult<()> {
    sqlx::query(
        r#"
        INSERT INTO media_pool (pool_kind, file_unique_id, file_id, source_chat_id, added_by_user_id)
        VALUES ($1, $2, $3, $4, $5)
        ON CONFLICT (source_chat_id, file_unique_id) DO UPDATE SET
            file_id = EXCLUDED.file_id,
            usage_count = media_pool.usage_count + 1,
            updated_at = NOW()
        "#,
    )
    .bind(pool_kind)
    .bind(file_unique_id)
    .bind(file_id)
    .bind(source_chat_id)
    .bind(added_by_user_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn fetch_gifs(
    pool: &PgPool,
    scope_chat_id: Option<i64>,
    approved_only: bool,
    limit: i64,
) -> AppResult<Vec<MediaPoolItem>> {
    let status = if approved_only {
        "approved"
    } else {
        "unreviewed"
    };
    let pivot: f64 = rand::rng().random();
    let rows = if let Some(chat_id) = scope_chat_id {
        sqlx::query_as::<_, MediaPoolItem>(
            r#"
            SELECT id, pool_kind, file_unique_id, file_id, status, usage_count, score
            FROM (
                (
                    SELECT id, pool_kind, file_unique_id, file_id, status, usage_count, score, 0 AS grp, rand_key
                    FROM media_pool
                    WHERE pool_kind = 'gif' AND status = $1 AND source_chat_id = $2 AND rand_key >= $3
                    ORDER BY rand_key ASC
                    LIMIT $4
                )
                UNION ALL
                (
                    SELECT id, pool_kind, file_unique_id, file_id, status, usage_count, score, 1 AS grp, rand_key
                    FROM media_pool
                    WHERE pool_kind = 'gif' AND status = $1 AND source_chat_id = $2 AND rand_key < $3
                    ORDER BY rand_key ASC
                    LIMIT $4
                )
            ) sub
            ORDER BY grp ASC, rand_key ASC
            LIMIT $4
            "#,
        )
        .bind(status)
        .bind(chat_id)
        .bind(pivot)
        .bind(limit)
        .fetch_all(pool)
        .await?
    } else {
        sqlx::query_as::<_, MediaPoolItem>(
            r#"
            SELECT id, pool_kind, file_unique_id, file_id, status, usage_count, score
            FROM (
                (
                    SELECT id, pool_kind, file_unique_id, file_id, status, usage_count, score, 0 AS grp, rand_key
                    FROM media_pool
                    WHERE pool_kind = 'gif' AND status = $1 AND rand_key >= $2
                    ORDER BY rand_key ASC
                    LIMIT $3
                )
                UNION ALL
                (
                    SELECT id, pool_kind, file_unique_id, file_id, status, usage_count, score, 1 AS grp, rand_key
                    FROM media_pool
                    WHERE pool_kind = 'gif' AND status = $1 AND rand_key < $2
                    ORDER BY rand_key ASC
                    LIMIT $3
                )
            ) sub
            ORDER BY grp ASC, rand_key ASC
            LIMIT $3
            "#,
        )
        .bind(status)
        .bind(pivot)
        .bind(limit)
        .fetch_all(pool)
        .await?
    };
    Ok(rows)
}

pub async fn fetch_stickers(
    pool: &PgPool,
    scope_chat_id: Option<i64>,
    frequent_mode: bool,
    limit: i64,
) -> AppResult<Vec<MediaPoolItem>> {
    let rows = if frequent_mode {
        if let Some(chat_id) = scope_chat_id {
            sqlx::query_as::<_, MediaPoolItem>(
                r#"
                SELECT id, pool_kind, file_unique_id, file_id, status, usage_count, score
                FROM media_pool
                WHERE pool_kind = 'sticker'
                  AND status <> 'banned'
                  AND source_chat_id = $1
                ORDER BY rank_score DESC, rand_key ASC
                LIMIT $2
                "#,
            )
            .bind(chat_id)
            .bind(limit)
            .fetch_all(pool)
            .await?
        } else {
            sqlx::query_as::<_, MediaPoolItem>(
                r#"
                SELECT id, pool_kind, file_unique_id, file_id, status, usage_count, score
                FROM media_pool
                WHERE pool_kind = 'sticker'
                  AND status <> 'banned'
                ORDER BY rank_score DESC, rand_key ASC
                LIMIT $1
                "#,
            )
            .bind(limit)
            .fetch_all(pool)
            .await?
        }
    } else {
        let pivot: f64 = rand::rng().random();
        if let Some(chat_id) = scope_chat_id {
            sqlx::query_as::<_, MediaPoolItem>(
                r#"
                SELECT id, pool_kind, file_unique_id, file_id, status, usage_count, score
                FROM (
                    (
                        SELECT id, pool_kind, file_unique_id, file_id, status, usage_count, score, 0 AS grp, rand_key
                        FROM media_pool
                        WHERE pool_kind = 'sticker' AND status = 'unreviewed' AND source_chat_id = $1 AND rand_key >= $2
                        ORDER BY rand_key ASC
                        LIMIT $3
                    )
                    UNION ALL
                    (
                        SELECT id, pool_kind, file_unique_id, file_id, status, usage_count, score, 1 AS grp, rand_key
                        FROM media_pool
                        WHERE pool_kind = 'sticker' AND status = 'unreviewed' AND source_chat_id = $1 AND rand_key < $2
                        ORDER BY rand_key ASC
                        LIMIT $3
                    )
                ) sub
                ORDER BY grp ASC, rand_key ASC
                LIMIT $3
                "#,
            )
            .bind(chat_id)
            .bind(pivot)
            .bind(limit)
            .fetch_all(pool)
            .await?
        } else {
            sqlx::query_as::<_, MediaPoolItem>(
                r#"
                SELECT id, pool_kind, file_unique_id, file_id, status, usage_count, score
                FROM (
                    (
                        SELECT id, pool_kind, file_unique_id, file_id, status, usage_count, score, 0 AS grp, rand_key
                        FROM media_pool
                        WHERE pool_kind = 'sticker' AND status = 'unreviewed' AND rand_key >= $1
                        ORDER BY rand_key ASC
                        LIMIT $2
                    )
                    UNION ALL
                    (
                        SELECT id, pool_kind, file_unique_id, file_id, status, usage_count, score, 1 AS grp, rand_key
                        FROM media_pool
                        WHERE pool_kind = 'sticker' AND status = 'unreviewed' AND rand_key < $1
                        ORDER BY rand_key ASC
                        LIMIT $2
                    )
                ) sub
                ORDER BY grp ASC, rand_key ASC
                LIMIT $2
                "#,
            )
            .bind(pivot)
            .bind(limit)
            .fetch_all(pool)
            .await?
        }
    };
    Ok(rows)
}

pub async fn prune_old_sent_media(pool: &PgPool, max_age_days: i64) -> AppResult<u64> {
    let days = max_age_days.clamp(1, 3650) as i32;
    let res = sqlx::query(
        "DELETE FROM bot_sent_media WHERE created_at < NOW() - make_interval(days => $1)",
    )
    .bind(days)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn record_bot_sent_media(
    pool: &PgPool,
    chat_id: i64,
    message_id: i32,
    media_id: i64,
) -> AppResult<()> {
    sqlx::query(
        r#"
        INSERT INTO bot_sent_media (chat_id, message_id, media_id)
        VALUES ($1, $2, $3)
        ON CONFLICT (chat_id, message_id) DO UPDATE SET
            media_id = EXCLUDED.media_id,
            created_at = NOW()
        "#,
    )
    .bind(chat_id)
    .bind(message_id)
    .bind(media_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn vote_on_sent_media(
    pool: &PgPool,
    chat_id: i64,
    replied_message_id: i32,
    user_id: i64,
    vote: i16,
) -> AppResult<Option<MediaVoteOutcome>> {
    let mut tx = pool.begin().await?;
    let media_id = sqlx::query_scalar::<_, i64>(
        "SELECT media_id FROM bot_sent_media WHERE chat_id = $1 AND message_id = $2",
    )
    .bind(chat_id)
    .bind(replied_message_id)
    .fetch_optional(&mut *tx)
    .await?;

    let Some(media_id) = media_id else {
        tx.rollback().await?;
        return Ok(None);
    };

    sqlx::query(
        r#"
        INSERT INTO media_votes (media_id, user_id, vote)
        VALUES ($1, $2, $3)
        ON CONFLICT (media_id, user_id) DO UPDATE SET
            vote = EXCLUDED.vote,
            created_at = NOW()
        "#,
    )
    .bind(media_id)
    .bind(user_id)
    .bind(vote)
    .execute(&mut *tx)
    .await?;

    let (upvotes, downvotes): (i64, i64) = sqlx::query_as(
        r#"
        SELECT
            COUNT(*) FILTER (WHERE vote > 0)::BIGINT,
            COUNT(*) FILTER (WHERE vote < 0)::BIGINT
        FROM media_votes
        WHERE media_id = $1
        "#,
    )
    .bind(media_id)
    .fetch_one(&mut *tx)
    .await?;

    let score = (upvotes - downvotes) as i32;
    let new_status = if vote < 0 && score <= -1 {
        "banned"
    } else if score >= 1 {
        "approved"
    } else {
        "unreviewed"
    };

    let pool_kind = sqlx::query_scalar::<_, String>(
        r#"
        UPDATE media_pool
        SET upvotes = $2,
            downvotes = $3,
            score = $4,
            status = $5,
            updated_at = NOW()
        WHERE id = $1
        RETURNING pool_kind
        "#,
    )
    .bind(media_id)
    .bind(upvotes as i32)
    .bind(downvotes as i32)
    .bind(score)
    .bind(new_status)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(Some(MediaVoteOutcome {
        media_id,
        pool_kind,
        new_status: new_status.to_owned(),
        score,
    }))
}

pub async fn toggle_gif_enabled(pool: &PgPool, chat_id: i64) -> AppResult<bool> {
    let enabled = sqlx::query_scalar::<_, bool>(
        r#"
        UPDATE chats
        SET gif_enabled = NOT gif_enabled, updated_at = NOW()
        WHERE chat_id = $1
        RETURNING gif_enabled
        "#,
    )
    .bind(chat_id)
    .fetch_one(pool)
    .await?;
    Ok(enabled)
}

pub async fn is_gif_enabled(pool: &PgPool, chat_id: i64) -> AppResult<bool> {
    let enabled = sqlx::query_scalar::<_, bool>("SELECT gif_enabled FROM chats WHERE chat_id = $1")
        .bind(chat_id)
        .fetch_optional(pool)
        .await?
        .unwrap_or(true);
    Ok(enabled)
}

pub async fn find_next_unseen_rule_episode(
    pool: &PgPool,
    user_id: i64,
    available_files: &[String],
) -> AppResult<Option<String>> {
    if available_files.is_empty() {
        return Ok(None);
    }
    let seen = sqlx::query_scalar::<_, String>(
        "SELECT filename FROM rule_episodes_sent WHERE user_id = $1",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;

    Ok(available_files
        .iter()
        .find(|f| !seen.iter().any(|s| s == *f))
        .cloned())
}

pub async fn mark_rule_episode_sent(pool: &PgPool, user_id: i64, filename: &str) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO rule_episodes_sent (user_id, filename) VALUES ($1, $2) ON CONFLICT DO NOTHING",
    )
    .bind(user_id)
    .bind(filename)
    .execute(pool)
    .await?;
    Ok(())
}
