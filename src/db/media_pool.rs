use std::collections::HashSet;
use std::time::Duration;

use rand::RngExt;
use sqlx::{FromRow, PgPool, QueryBuilder};
use tokio::time::timeout;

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

#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct MediaVoteOutcome {
    pub media_id: i64,
    pub pool_kind: String,
    pub new_status: String,
    pub score: i32,
}

/// One inline-public media row after deduplication and tag filtering.
#[derive(Debug, Clone, FromRow)]
pub struct InlinePublicMediaRow {
    pub id: i64,
    pub pool_kind: String,
    pub file_unique_id: String,
    pub file_id: String,
    pub media_format: Option<String>,
    pub emoji: Option<String>,
    pub inline_tags: Option<String>,
    pub rank_score: i64,
}

/// Where an inline publish/unpublish operation should be applied.
#[derive(Debug, Clone)]
pub enum InlinePublishTarget {
    Direct {
        chat_id: i64,
        pool_kind: String,
        file_unique_id: String,
        file_id: String,
        media_format: Option<String>,
        emoji: Option<String>,
        sticker_set_name: Option<String>,
    },
    SentMessage {
        chat_id: i64,
        message_id: i32,
    },
    ByFileUniqueId {
        file_unique_id: String,
    },
}

/// Result of an inline publish/unpublish operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlinePublishOutcome {
    Updated {
        file_unique_id: String,
        inline_public: bool,
        tags: Option<String>,
    },
    BlockedGoldPool,
    BlockedBanned,
    NotFound,
    WrongKind,
}

pub async fn index_media(
    pool: &PgPool,
    pool_kind: &str,
    file_unique_id: &str,
    file_id: &str,
    source_chat_id: i64,
    added_by_user_id: Option<i64>,
) -> AppResult<()> {
    index_media_with_meta(
        pool,
        pool_kind,
        file_unique_id,
        file_id,
        source_chat_id,
        added_by_user_id,
        None,
        None,
    )
    .await
}

/// Index media with optional inline metadata. On conflict the format and emoji
/// are refreshed via COALESCE, while inline_public is never touched here.
#[allow(clippy::too_many_arguments)]
pub async fn index_media_with_meta(
    pool: &PgPool,
    pool_kind: &str,
    file_unique_id: &str,
    file_id: &str,
    source_chat_id: i64,
    added_by_user_id: Option<i64>,
    media_format: Option<&str>,
    emoji: Option<&str>,
) -> AppResult<()> {
    sqlx::query(
        r#"
        INSERT INTO media_pool (pool_kind, file_unique_id, file_id, source_chat_id, added_by_user_id, media_format, emoji)
        VALUES ($1, $2, $3, $4, $5, $6, $7)
        ON CONFLICT (source_chat_id, file_unique_id) DO UPDATE SET
            file_id = EXCLUDED.file_id,
            media_format = COALESCE(EXCLUDED.media_format, media_pool.media_format),
            emoji = COALESCE(EXCLUDED.emoji, media_pool.emoji),
            usage_count = media_pool.usage_count + 1,
            updated_at = NOW()
        "#,
    )
    .bind(pool_kind)
    .bind(file_unique_id)
    .bind(file_id)
    .bind(source_chat_id)
    .bind(added_by_user_id)
    .bind(media_format)
    .bind(emoji)
    .execute(pool)
    .await?;
    Ok(())
}

/// Collapse whitespace, strip control characters and cap tags at 200 chars.
pub fn sanitize_inline_tags(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    let mut collapsed = String::with_capacity(raw.len());
    let mut prev_space = true;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !prev_space && !collapsed.is_empty() {
                collapsed.push(' ');
                prev_space = true;
            }
        } else if ch.is_control() {
            continue;
        } else {
            collapsed.push(ch);
            prev_space = false;
        }
    }
    while collapsed.ends_with(' ') {
        collapsed.pop();
    }
    if collapsed.is_empty() {
        return None;
    }
    let truncated: String = collapsed.chars().take(200).collect();
    Some(truncated)
}

/// Escape LIKE/ILIKE wildcards so a user term is matched literally.
pub fn escape_like_term(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '%' | '_' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

/// Publish or unpublish media for inline mode. Unpublish resets every row
/// sharing the same file_unique_id so duplicates in other chats stop being
/// served at the same time.
pub async fn set_media_inline_public(
    pool: &PgPool,
    target: InlinePublishTarget,
    expected_kind: &str,
    inline_public: bool,
    tags: Option<&str>,
    approved_by: Option<i64>,
) -> AppResult<InlinePublishOutcome> {
    let tags = sanitize_inline_tags(tags);
    let mut tx = pool.begin().await?;

    let (pool_kind, file_unique_id, media_format, emoji, sticker_set_name, direct_insert) =
        match target {
            InlinePublishTarget::Direct {
                chat_id,
                pool_kind,
                file_unique_id,
                file_id,
                media_format,
                emoji,
                sticker_set_name,
            } => (
                pool_kind,
                file_unique_id,
                media_format,
                emoji,
                sticker_set_name,
                Some((chat_id, file_id)),
            ),
            InlinePublishTarget::SentMessage {
                chat_id,
                message_id,
            } => {
                let row: Option<(String, String, Option<String>, Option<String>)> = sqlx::query_as(
                    r#"
                    SELECT p.pool_kind, p.file_unique_id, p.media_format, p.emoji
                    FROM bot_sent_media s
                    JOIN media_pool p ON p.id = s.media_id
                    WHERE s.chat_id = $1 AND s.message_id = $2
                    "#,
                )
                .bind(chat_id)
                .bind(message_id)
                .fetch_optional(&mut *tx)
                .await?;
                let Some((pool_kind, file_unique_id, media_format, emoji)) = row else {
                    tx.rollback().await?;
                    return Ok(InlinePublishOutcome::NotFound);
                };
                (pool_kind, file_unique_id, media_format, emoji, None, None)
            }
            InlinePublishTarget::ByFileUniqueId { file_unique_id } => {
                let row: Option<(String, Option<String>, Option<String>)> = sqlx::query_as(
                    r#"
                    SELECT pool_kind, media_format, emoji
                    FROM media_pool
                    WHERE file_unique_id = $1
                    ORDER BY id
                    LIMIT 1
                    "#,
                )
                .bind(&file_unique_id)
                .fetch_optional(&mut *tx)
                .await?;
                let Some((pool_kind, media_format, emoji)) = row else {
                    tx.rollback().await?;
                    return Ok(InlinePublishOutcome::NotFound);
                };
                (pool_kind, file_unique_id, media_format, emoji, None, None)
            }
        };

    if pool_kind != expected_kind {
        tx.rollback().await?;
        return Ok(InlinePublishOutcome::WrongKind);
    }

    if inline_public {
        // Gold pool guard: a sticker that already lives in a pack is never
        // republished inline.
        let in_pack_items = sqlx::query_scalar::<_, bool>(
            r#"
            SELECT EXISTS (
                SELECT 1 FROM sticker_pack_items WHERE sticker_file_unique_id = $1
            )
            "#,
        )
        .bind(&file_unique_id)
        .fetch_one(&mut *tx)
        .await?;
        let in_named_pack = if let Some(set_name) = sticker_set_name.as_deref() {
            sqlx::query_scalar::<_, bool>(
                r#"
                SELECT EXISTS (
                    SELECT 1 FROM sticker_packs WHERE LOWER(pack_name) = LOWER($1)
                )
                "#,
            )
            .bind(set_name)
            .fetch_one(&mut *tx)
            .await?
        } else {
            false
        };
        if in_pack_items || in_named_pack {
            tx.rollback().await?;
            return Ok(InlinePublishOutcome::BlockedGoldPool);
        }

        // Banned rows are never published inline.
        let banned = sqlx::query_scalar::<_, bool>(
            r#"
            SELECT EXISTS (
                SELECT 1 FROM media_pool
                WHERE file_unique_id = $1 AND status = 'banned'
            )
            "#,
        )
        .bind(&file_unique_id)
        .fetch_one(&mut *tx)
        .await?;
        if banned {
            tx.rollback().await?;

            return Ok(InlinePublishOutcome::BlockedBanned);
        }

        // source_chat_id = 0 is the owner DM sentinel. Known media keeps its original
        // provenance, so no extra sentinel row is added for it.
        let already_pooled = matches!(direct_insert, Some((0, _)))
            && sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM media_pool WHERE file_unique_id = $1)",
            )
            .bind(&file_unique_id)
            .fetch_one(&mut *tx)
            .await?;

        if let Some((chat_id, file_id)) = direct_insert
            && !already_pooled
        {
            sqlx::query(
                r#"
                INSERT INTO media_pool (pool_kind, file_unique_id, file_id, source_chat_id, added_by_user_id, media_format, emoji)
                VALUES ($1, $2, $3, $4, $5, $6, $7)
                ON CONFLICT (source_chat_id, file_unique_id) DO NOTHING
                "#,
            )
            .bind(&pool_kind)
            .bind(&file_unique_id)
            .bind(&file_id)
            .bind(chat_id)
            .bind(approved_by)
            .bind(&media_format)
            .bind(&emoji)
            .execute(&mut *tx)
            .await?;
        }

        sqlx::query(
            r#"
            UPDATE media_pool
            SET media_format = COALESCE($1, media_pool.media_format),
                emoji = COALESCE($2, media_pool.emoji),
                inline_tags = CASE WHEN $3::text IS NOT NULL AND btrim($3::text) <> ''
                                   THEN $3
                                   ELSE media_pool.inline_tags END,
                inline_public = TRUE,
                inline_approved_by = $4,
                inline_approved_at = NOW(),
                updated_at = NOW()
            WHERE file_unique_id = $5
            "#,
        )
        .bind(&media_format)
        .bind(&emoji)
        .bind(tags.as_deref())
        .bind(approved_by)
        .bind(&file_unique_id)
        .execute(&mut *tx)
        .await?;
    } else {
        // Unpublish: reset every row with the same file_unique_id.
        sqlx::query(
            r#"
            UPDATE media_pool
            SET inline_public = FALSE,
                inline_approved_by = NULL,
                inline_approved_at = NULL,
                updated_at = NOW()
            WHERE file_unique_id = $1
            "#,
        )
        .bind(&file_unique_id)
        .execute(&mut *tx)
        .await?;
    }

    let final_tags: Option<String> = sqlx::query_scalar(
        r#"
        SELECT inline_tags
        FROM media_pool
        WHERE file_unique_id = $1
        ORDER BY id
        LIMIT 1
        "#,
    )
    .bind(&file_unique_id)
    .fetch_optional(&mut *tx)
    .await?
    .flatten();

    tx.commit().await?;
    Ok(InlinePublishOutcome::Updated {
        file_unique_id,
        inline_public,
        tags: final_tags,
    })
}

/// Search inline-public media. Read-only transaction with a 1500 ms statement
/// timeout guarded by a 1600 ms tokio timeout. Terms are matched caselessly
/// against emoji and inline tags; results are deduplicated per file_unique_id
/// and paginated with a keyset cursor (rank_score, id).
pub async fn search_inline_public_media(
    pool: &PgPool,
    pool_kind: &str,
    terms: &[String],
    cursor: Option<(i64, i64)>,
    limit: i64,
) -> AppResult<Vec<InlinePublicMediaRow>> {
    let terms: Vec<String> = terms
        .iter()
        .take(6)
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect();

    let fut = async {
        let mut tx = pool.begin().await?;
        sqlx::query("SET TRANSACTION READ ONLY")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL statement_timeout = '1500ms'")
            .execute(&mut *tx)
            .await?;

        let mut qb = QueryBuilder::new(
            r#"
            WITH dedup AS (
                SELECT DISTINCT ON (file_unique_id)
                       id, pool_kind, file_unique_id, file_id,
                       media_format, emoji, inline_tags, rank_score
                FROM media_pool
                WHERE inline_public = TRUE
                  AND status <> 'banned'
                  AND NOT EXISTS (
                      SELECT 1
                      FROM media_pool banned_dup
                      WHERE banned_dup.file_unique_id = media_pool.file_unique_id
                        AND banned_dup.status = 'banned'
                  )
                  AND pool_kind = "#,
        );
        qb.push_bind(pool_kind);
        qb.push(
            r#"
                  AND (
                      pool_kind <> 'sticker'
                      OR NOT EXISTS (
                          SELECT 1
                          FROM sticker_pack_items spi
                          WHERE spi.sticker_file_unique_id = media_pool.file_unique_id
                      )
                  )
            "#,
        );

        if !terms.is_empty() {
            qb.push(" AND (");
            for (i, term) in terms.iter().enumerate() {
                if i > 0 {
                    qb.push(" AND ");
                }
                qb.push("COALESCE(emoji, '') || ' ' || COALESCE(inline_tags, '') ILIKE ");
                qb.push_bind(format!("%{}%", escape_like_term(term)));
                qb.push(" ESCAPE '\\'");
            }
            qb.push(")");
        }

        qb.push(
            r#"
                ORDER BY file_unique_id, rank_score DESC, id DESC
            )
            SELECT id, pool_kind, file_unique_id, file_id,
                   media_format, emoji, inline_tags, rank_score
            FROM dedup
            "#,
        );

        if let Some((c0, c1)) = cursor {
            qb.push(" WHERE rank_score < ");
            qb.push_bind(c0);
            qb.push(" OR (rank_score = ");
            qb.push_bind(c0);
            qb.push(" AND id < ");
            qb.push_bind(c1);
            qb.push(")");
        }

        qb.push(" ORDER BY rank_score DESC, id DESC LIMIT ");
        qb.push_bind(limit);

        let rows = qb
            .build_query_as::<InlinePublicMediaRow>()
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok::<Vec<InlinePublicMediaRow>, sqlx::Error>(rows)
    };

    match timeout(Duration::from_millis(1600), fut).await {
        Ok(res) => res.map_err(Into::into),
        Err(_elapsed) => Err(crate::error::AppError::Other(anyhow::anyhow!(
            "inline public media search timed out"
        ))),
    }
}

/// Apply the configured threshold before serving updates. Keep indexed status
/// lookups on the read path and repair legacy negative scores in small batches.
pub async fn reconcile_statuses(
    conn: &mut sqlx::PgConnection,
    gif_approval_score: i32,
) -> AppResult<()> {
    let mut cursor = 0_i64;
    loop {
        let last: Option<i64> = sqlx::query_scalar(
            r#"
            WITH classified AS (
                SELECT id, score, status,
                       CASE WHEN score < 0 THEN 'banned'
                            WHEN score >= CASE WHEN pool_kind = 'gif' THEN $2 ELSE 1 END THEN 'approved'
                            ELSE 'unreviewed' END AS expected
                FROM media_pool WHERE id > $1 AND status <> 'banned'
            ), batch AS (
                SELECT * FROM classified WHERE status <> expected ORDER BY id LIMIT 1000
            ), changed AS (
                UPDATE media_pool p SET status = b.expected, updated_at = NOW()
                FROM batch b WHERE p.id = b.id AND p.score = b.score AND p.status = b.status
                RETURNING p.id
            )
            SELECT MAX(id) FROM changed
            "#,
        )
        .bind(cursor)
        .bind(gif_approval_score)
        .fetch_one(&mut *conn)
        .await?;
        let Some(last) = last else {
            return Ok(());
        };
        cursor = last;
    }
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
        let fetch_limit = (limit.saturating_mul(3)).clamp(limit, 36);
        let raw = sqlx::query_as::<_, MediaPoolItem>(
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
        .bind(fetch_limit)
        .fetch_all(pool)
        .await?;
        let mut seen = HashSet::with_capacity(limit.max(0) as usize);
        raw.into_iter()
            .filter(|item| seen.insert(item.file_unique_id.clone()))
            .take(limit.max(0) as usize)
            .collect()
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
    gif_approval_score: i32,
) -> AppResult<Option<MediaVoteOutcome>> {
    let mut tx = pool.begin().await?;
    // Different bot messages may refer to the same file. Serialize before changing
    // a vote so that the next tally sees the previous voter's committed change.
    let media_id = sqlx::query_scalar::<_, i64>(
        "SELECT p.id FROM bot_sent_media s JOIN media_pool p ON p.id = s.media_id
         WHERE s.chat_id = $1 AND s.message_id = $2 FOR NO KEY UPDATE OF p",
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

    let outcome = recount_votes(&mut tx, &[media_id], gif_approval_score)
        .await?
        .pop();
    tx.commit().await?;
    Ok(outcome)
}

/// The caller holds the affected media_pool rows until commit.
pub(super) async fn recount_votes(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    media_ids: &[i64],
    gif_approval_score: i32,
) -> AppResult<Vec<MediaVoteOutcome>> {
    let rows = sqlx::query_as::<_, MediaVoteOutcome>(
        r#"
        WITH tally AS (
            SELECT media_id, COUNT(*) FILTER (WHERE vote > 0)::int AS upvotes,
                   COUNT(*) FILTER (WHERE vote < 0)::int AS downvotes,
                   SUM(vote)::int AS score
            FROM media_votes WHERE media_id = ANY($1)
            GROUP BY media_id
        )
        UPDATE media_pool p
        SET upvotes = t.upvotes, downvotes = t.downvotes, score = t.score,
            status = CASE WHEN t.score < 0 THEN 'banned'
                          WHEN t.score >= CASE WHEN p.pool_kind = 'gif' THEN $2 ELSE 1 END THEN 'approved'
                          ELSE 'unreviewed' END,
            inline_public = CASE WHEN t.score < 0 THEN FALSE ELSE p.inline_public END,
            updated_at = NOW()
        FROM tally t WHERE p.id = t.media_id
        RETURNING p.id AS media_id, p.pool_kind, p.status AS new_status, p.score
        "#,
    )
    .bind(media_ids)
    .bind(gif_approval_score)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows)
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
