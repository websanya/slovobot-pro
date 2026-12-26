use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool, QueryBuilder};
use std::time::Duration;
use tokio::time::timeout;

use crate::error::AppResult;

#[derive(Debug, Clone, FromRow)]
pub struct CachedJoke {
    pub id: i64,
    pub body: String,
    pub source_url: Option<String>,
}

pub const FRESH_HOURS: i32 = 6;
const BEST_RETENTION_HOURS: i32 = 48;

#[derive(Debug, FromRow)]
pub struct AnekBufferStats {
    pub unserved: i64,
    pub fresh_unserved: i64,
    pub oldest_unserved_age_secs: Option<i64>,
}

pub fn hash_joke(body: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(body.trim().as_bytes());
    hex::encode(hasher.finalize())
}

pub async fn store_jokes(
    pool: &PgPool,
    category: &str,
    jokes: &[(String, Option<String>)],
) -> AppResult<usize> {
    if jokes.is_empty() {
        return Ok(0);
    }

    let mut hashes = Vec::with_capacity(jokes.len());
    let mut bodies = Vec::with_capacity(jokes.len());
    let mut urls: Vec<Option<&str>> = Vec::with_capacity(jokes.len());

    for (body, url) in jokes {
        let trimmed = body.trim();
        if trimmed.is_empty() {
            continue;
        }
        hashes.push(hash_joke(trimmed));
        bodies.push(trimmed);
        urls.push(url.as_deref());
    }

    if hashes.is_empty() {
        return Ok(0);
    }

    let retention_hours = match category {
        "fresh" => Some(FRESH_HOURS),
        "best" => Some(BEST_RETENTION_HOURS),
        _ => None,
    };
    let res = if let Some(hours) = retention_hours {
        let mut tx = pool.begin().await?;
        sqlx::query(
            "DELETE FROM anek_cache WHERE category = $1 AND fetched_at < NOW() - make_interval(hours => $2)",
        )
        .bind(category)
        .bind(hours)
        .execute(&mut *tx)
        .await?;

        let result = sqlx::query(
            r#"
            INSERT INTO anek_cache (category, content_hash, body, source_url)
            SELECT DISTINCT ON (h) $1, h, b, u
            FROM UNNEST($2::text[], $3::text[], $4::text[]) AS t(h, b, u)
            ORDER BY h, u NULLS LAST
            ON CONFLICT (category, content_hash) DO UPDATE
                SET fetched_at = NOW(), source_url = COALESCE(EXCLUDED.source_url, anek_cache.source_url)
            "#,
        )
        .bind(category)
        .bind(&hashes)
        .bind(&bodies)
        .bind(&urls)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        result
    } else {
        sqlx::query(
            r#"
            INSERT INTO anek_cache (category, content_hash, body, source_url)
            SELECT $4, h, b, u
            FROM UNNEST($1::text[], $2::text[], $3::text[]) AS t(h, b, u)
            ORDER BY h
            ON CONFLICT (category, content_hash) DO NOTHING
            "#,
        )
        .bind(&hashes)
        .bind(&bodies)
        .bind(&urls)
        .bind(category)
        .execute(pool)
        .await?
    };

    Ok(res.rows_affected() as usize)
}

pub async fn pop_lru_joke(pool: &PgPool, category: &str) -> AppResult<Option<CachedJoke>> {
    pop_joke(pool, category, None, false).await
}

pub(crate) async fn pop_joke(
    pool: &PgPool,
    category: &str,
    fresh_hours: Option<i32>,
    unserved_only: bool,
) -> AppResult<Option<CachedJoke>> {
    let mut tx = pool.begin().await?;
    let joke = sqlx::query_as::<_, CachedJoke>(
        r#"
        SELECT id, body, source_url
        FROM anek_cache
        WHERE category = $1
          AND ($2::integer IS NULL OR fetched_at >= NOW() - make_interval(hours => $2))
          AND (NOT $3 OR serve_count = 0)
        ORDER BY serve_count ASC, last_served_at ASC NULLS FIRST, id ASC
        LIMIT 1
        FOR UPDATE SKIP LOCKED
        "#,
    )
    .bind(category)
    .bind(fresh_hours)
    .bind(unserved_only)
    .fetch_optional(&mut *tx)
    .await?;

    let Some(joke) = joke else {
        tx.rollback().await?;
        return Ok(None);
    };

    sqlx::query(
        r#"
        UPDATE anek_cache
        SET serve_count = serve_count + 1, last_served_at = NOW()
        WHERE id = $1
        "#,
    )
    .bind(joke.id)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(Some(joke))
}

pub async fn count_category_buffer(
    pool: &PgPool,
    category: &str,
    fresh_hours: i32,
) -> AppResult<AnekBufferStats> {
    let stats = sqlx::query_as::<_, AnekBufferStats>(
        r#"
        SELECT COUNT(*) AS unserved,
               COUNT(*) FILTER (WHERE fetched_at >= NOW() - make_interval(hours => $2)) AS fresh_unserved,
               EXTRACT(EPOCH FROM (NOW() - MIN(fetched_at)))::BIGINT AS oldest_unserved_age_secs
        FROM anek_cache
        WHERE category = $1 AND serve_count = 0
        "#,
    )
    .bind(category)
    .bind(fresh_hours)
    .fetch_one(pool)
    .await?;
    Ok(stats)
}

/// Search cached anekdots by body text. Read-only transaction with a 1500 ms
/// statement timeout guarded by a 1600 ms tokio timeout. Bodies are deduplicated
/// by content_hash (newest row wins) and matched caselessly against up to six
/// terms; pagination uses a keyset cursor on id.
pub async fn search_inline_aneks(
    pool: &PgPool,
    terms: &[String],
    cursor_id: Option<i64>,
    limit: i64,
) -> AppResult<Vec<(i64, String)>> {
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
            SELECT MAX(id) AS id, (ARRAY_AGG(body ORDER BY id DESC))[1] AS body
            FROM anek_cache
            WHERE 1 = 1
            "#,
        );

        if !terms.is_empty() {
            for term in &terms {
                qb.push(" AND body ILIKE ");
                qb.push_bind(format!(
                    "%{}%",
                    crate::db::media_pool::escape_like_term(term)
                ));
                qb.push(" ESCAPE '\\'");
            }
        }

        qb.push(" GROUP BY content_hash");

        if let Some(cursor_id) = cursor_id {
            qb.push(" HAVING MAX(id) < ");
            qb.push_bind(cursor_id);
        }

        qb.push(" ORDER BY id DESC LIMIT ");
        qb.push_bind(limit);

        let rows = qb
            .build_query_as::<(i64, String)>()
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok::<Vec<(i64, String)>, sqlx::Error>(rows)
    };

    match timeout(Duration::from_millis(1600), fut).await {
        Ok(res) => res.map_err(Into::into),
        Err(_elapsed) => Err(crate::error::AppError::Other(anyhow::anyhow!(
            "inline anek search timed out"
        ))),
    }
}
