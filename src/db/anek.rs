use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool};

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
               COUNT(*) FILTER (WHERE fetched_at >= NOW() - make_interval(hours => $2)) AS fresh_unserved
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
