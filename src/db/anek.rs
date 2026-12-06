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
    let mut inserted = 0usize;
    for (body, url) in jokes {
        let trimmed = body.trim();
        if trimmed.is_empty() {
            continue;
        }
        let digest = hash_joke(trimmed);
        let res = sqlx::query(
            r#"
            INSERT INTO anek_cache (content_hash, body, source_url)
            VALUES ($1, $2, $3)
            ON CONFLICT (content_hash) DO NOTHING
            "#,
        )
        .bind(&digest)
        .bind(trimmed)
        .bind(url.as_deref())
        .execute(pool)
        .await?;
        if res.rows_affected() > 0 {
            inserted += 1;
        }
    }
    Ok(inserted)
}

pub async fn pop_lru_joke(pool: &PgPool) -> AppResult<Option<CachedJoke>> {
    let mut tx = pool.begin().await?;
    let joke = sqlx::query_as::<_, CachedJoke>(
        r#"
        SELECT id, body, source_url
        FROM anek_cache
        ORDER BY serve_count ASC, last_served_at ASC NULLS FIRST, RANDOM()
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
