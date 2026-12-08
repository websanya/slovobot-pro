use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool};

use crate::error::AppResult;

#[derive(Debug, Clone, FromRow)]
pub struct CachedJoke {
    pub id: i64,
    pub body: String,
    pub source_url: Option<String>,
}

pub fn hash_joke(body: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(body.trim().as_bytes());
    hex::encode(hasher.finalize())
}

pub async fn store_jokes(pool: &PgPool, jokes: &[(String, Option<String>)]) -> AppResult<usize> {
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

    let res = sqlx::query(
        r#"
        INSERT INTO anek_cache (content_hash, body, source_url)
        SELECT h, b, u
        FROM UNNEST($1::text[], $2::text[], $3::text[]) AS t(h, b, u)
        ON CONFLICT (content_hash) DO NOTHING
        "#,
    )
    .bind(&hashes)
    .bind(&bodies)
    .bind(&urls)
    .execute(pool)
    .await?;

    Ok(res.rows_affected() as usize)
}

pub async fn pop_lru_joke(pool: &PgPool) -> AppResult<Option<CachedJoke>> {
    let mut tx = pool.begin().await?;
    // Pure idx_anek_lru index lookup (O(1) without RANDOM() full sort)
    let joke = sqlx::query_as::<_, CachedJoke>(
        r#"
        SELECT id, body, source_url
        FROM anek_cache
        ORDER BY serve_count ASC, last_served_at ASC NULLS FIRST, id ASC
        LIMIT 1
        FOR UPDATE SKIP LOCKED
        "#,
    )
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

pub async fn count_unserved_jokes(pool: &PgPool) -> AppResult<i64> {
    let cnt = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*)::BIGINT FROM anek_cache WHERE serve_count = 0",
    )
    .fetch_one(pool)
    .await?;
    Ok(cnt)
}
