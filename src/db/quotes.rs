use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool};

use crate::error::AppResult;

#[derive(Debug, Clone, FromRow)]
pub struct QuoteSettings {
    pub scope_id: i64,
    pub output_format: String,
    pub scale: f32,
    pub include_reply: bool,
    pub include_media: bool,
    pub smart_crop: bool,
    pub show_role_badge: bool,
    pub sticker_emoji: String,
    pub active_pack_id: Option<i64>,
    pub bubble_style: String,
    pub backdrop_style: String,
    pub partial_quote_mode: String,
    pub show_topic_badge: bool,
}

impl QuoteSettings {
    pub fn default_for(scope_id: i64, default_scale: f32) -> Self {
        Self {
            scope_id,
            output_format: "webp".to_owned(),
            scale: default_scale.clamp(1.0, 4.0),
            include_reply: false,
            include_media: false,
            smart_crop: false,
            show_role_badge: true,
            sticker_emoji: "💜".to_owned(),
            active_pack_id: None,
            bubble_style: "glass".to_owned(),
            backdrop_style: "aurora".to_owned(),
            partial_quote_mode: "framed".to_owned(),
            show_topic_badge: true,
        }
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct StickerPackRow {
    pub id: i64,
    pub chat_id: i64,
    pub pack_index: i32,
    pub owner_user_id: i64,
    pub pack_name: String,
    pub pack_title: String,
    pub sticker_count: i32,
    pub is_active: bool,
    pub is_deleted: bool,
    pub owner_unreachable: bool,
}

#[derive(Debug, Clone, FromRow)]
pub struct StickerUsageRow {
    pub file_unique_id: String,
    pub file_id: String,
    pub set_name: Option<String>,
    pub emoji: Option<String>,
    pub use_count: i64,
}

#[derive(Debug, Clone, FromRow)]
pub struct TopPackUsageRow {
    pub set_name: String,
    pub total_uses: i64,
    pub unique_stickers: i64,
}

#[derive(Debug, Clone)]
pub enum LinkPackOutcome {
    Linked(StickerPackRow),
    Reactivated(StickerPackRow),
    BoundToAnotherChat,
}

pub async fn get_or_default_settings(
    pool: &PgPool,
    scope_id: i64,
    default_scale: f32,
) -> AppResult<QuoteSettings> {
    let row = sqlx::query_as::<_, QuoteSettings>(
        r#"
        SELECT scope_id, output_format, scale, include_reply, include_media,
               smart_crop, show_role_badge, sticker_emoji, active_pack_id,
               bubble_style, backdrop_style, partial_quote_mode, show_topic_badge
        FROM quote_settings
        WHERE scope_id = $1
        "#,
    )
    .bind(scope_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.unwrap_or_else(|| QuoteSettings::default_for(scope_id, default_scale)))
}

pub async fn upsert_settings(pool: &PgPool, settings: &QuoteSettings) -> AppResult<()> {
    sqlx::query(
        r#"
        INSERT INTO quote_settings (
            scope_id, output_format, scale, include_reply, include_media,
            smart_crop, show_role_badge, sticker_emoji, active_pack_id,
            bubble_style, backdrop_style, partial_quote_mode, show_topic_badge, updated_at
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, NOW())
        ON CONFLICT (scope_id) DO UPDATE SET
            output_format = EXCLUDED.output_format,
            scale = EXCLUDED.scale,
            include_reply = EXCLUDED.include_reply,
            include_media = EXCLUDED.include_media,
            smart_crop = EXCLUDED.smart_crop,
            show_role_badge = EXCLUDED.show_role_badge,
            sticker_emoji = EXCLUDED.sticker_emoji,
            active_pack_id = EXCLUDED.active_pack_id,
            bubble_style = EXCLUDED.bubble_style,
            backdrop_style = EXCLUDED.backdrop_style,
            partial_quote_mode = EXCLUDED.partial_quote_mode,
            show_topic_badge = EXCLUDED.show_topic_badge,
            updated_at = NOW()
        "#,
    )
    .bind(settings.scope_id)
    .bind(&settings.output_format)
    .bind(settings.scale)
    .bind(settings.include_reply)
    .bind(settings.include_media)
    .bind(settings.smart_crop)
    .bind(settings.show_role_badge)
    .bind(&settings.sticker_emoji)
    .bind(settings.active_pack_id)
    .bind(&settings.bubble_style)
    .bind(&settings.backdrop_style)
    .bind(&settings.partial_quote_mode)
    .bind(settings.show_topic_badge)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn get_active_pack(pool: &PgPool, chat_id: i64) -> AppResult<Option<StickerPackRow>> {
    let row = sqlx::query_as::<_, StickerPackRow>(
        r#"
        SELECT id, chat_id, pack_index, owner_user_id, pack_name, pack_title,
               sticker_count, is_active, is_deleted, owner_unreachable
        FROM sticker_packs
        WHERE chat_id = $1 AND is_active = TRUE AND is_deleted = FALSE
        ORDER BY id DESC
        LIMIT 1
        "#,
    )
    .bind(chat_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn list_chat_packs(pool: &PgPool, chat_id: i64) -> AppResult<Vec<StickerPackRow>> {
    let rows = sqlx::query_as::<_, StickerPackRow>(
        r#"
        SELECT id, chat_id, pack_index, owner_user_id, pack_name, pack_title,
               sticker_count, is_active, is_deleted, owner_unreachable
        FROM sticker_packs
        WHERE chat_id = $1 AND is_deleted = FALSE
        ORDER BY pack_index ASC
        "#,
    )
    .bind(chat_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn get_pack_by_index(
    pool: &PgPool,
    chat_id: i64,
    pack_index: i32,
) -> AppResult<Option<StickerPackRow>> {
    let row = sqlx::query_as::<_, StickerPackRow>(
        r#"
        SELECT id, chat_id, pack_index, owner_user_id, pack_name, pack_title,
               sticker_count, is_active, is_deleted, owner_unreachable
        FROM sticker_packs
        WHERE chat_id = $1 AND pack_index = $2 AND is_deleted = FALSE
        "#,
    )
    .bind(chat_id)
    .bind(pack_index)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn get_pack_by_id(
    pool: &PgPool,
    chat_id: i64,
    pack_id: i64,
) -> AppResult<Option<StickerPackRow>> {
    let row = sqlx::query_as::<_, StickerPackRow>(
        r#"
        SELECT id, chat_id, pack_index, owner_user_id, pack_name, pack_title,
               sticker_count, is_active, is_deleted, owner_unreachable
        FROM sticker_packs
        WHERE chat_id = $1 AND id = $2 AND is_deleted = FALSE
        "#,
    )
    .bind(chat_id)
    .bind(pack_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn get_pack_by_name(
    pool: &PgPool,
    chat_id: i64,
    pack_name: &str,
) -> AppResult<Option<StickerPackRow>> {
    let row = sqlx::query_as::<_, StickerPackRow>(
        r#"
        SELECT id, chat_id, pack_index, owner_user_id, pack_name, pack_title,
               sticker_count, is_active, is_deleted, owner_unreachable
        FROM sticker_packs
        WHERE chat_id = $1 AND LOWER(pack_name) = LOWER($2) AND is_deleted = FALSE
        "#,
    )
    .bind(chat_id)
    .bind(pack_name)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn next_pack_index(pool: &PgPool, chat_id: i64) -> AppResult<i32> {
    let next = sqlx::query_scalar::<_, i32>(
        "SELECT (COALESCE(MAX(pack_index), 0) + 1)::INTEGER FROM sticker_packs WHERE chat_id = $1",
    )
    .bind(chat_id)
    .fetch_one(pool)
    .await?;
    Ok(next)
}

pub async fn create_pack_record(
    pool: &PgPool,
    chat_id: i64,
    pack_index: i32,
    owner_user_id: i64,
    pack_name: &str,
    pack_title: &str,
    initial_count: i32,
) -> AppResult<StickerPackRow> {
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE sticker_packs SET is_active = FALSE WHERE chat_id = $1")
        .bind(chat_id)
        .execute(&mut *tx)
        .await?;

    let row = sqlx::query_as::<_, StickerPackRow>(
        r#"
        INSERT INTO sticker_packs (
            chat_id, pack_index, owner_user_id, pack_name, pack_title,
            sticker_count, is_active, is_deleted, owner_unreachable
        )
        VALUES ($1, $2, $3, $4, $5, $6, TRUE, FALSE, FALSE)
        RETURNING id, chat_id, pack_index, owner_user_id, pack_name, pack_title,
                  sticker_count, is_active, is_deleted, owner_unreachable
        "#,
    )
    .bind(chat_id)
    .bind(pack_index)
    .bind(owner_user_id)
    .bind(pack_name)
    .bind(pack_title)
    .bind(initial_count.max(1))
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row)
}

/// Link an existing bot-created sticker pack to `chat_id` and make it active.
/// Refuses to steal a pack already actively bound to another chat.
pub async fn link_existing_pack(
    pool: &PgPool,
    chat_id: i64,
    owner_user_id: i64,
    pack_name: &str,
    pack_title: &str,
    sticker_count: i32,
) -> AppResult<LinkPackOutcome> {
    let mut tx = pool.begin().await?;
    let existing = sqlx::query_as::<_, StickerPackRow>(
        r#"
        SELECT id, chat_id, pack_index, owner_user_id, pack_name, pack_title,
               sticker_count, is_active, is_deleted, owner_unreachable
        FROM sticker_packs
        WHERE LOWER(pack_name) = LOWER($1)
        FOR UPDATE
        "#,
    )
    .bind(pack_name)
    .fetch_optional(&mut *tx)
    .await?;

    if let Some(row) = existing {
        if row.chat_id != chat_id && !row.is_deleted {
            tx.rollback().await?;
            return Ok(LinkPackOutcome::BoundToAnotherChat);
        }
        sqlx::query("UPDATE sticker_packs SET is_active = FALSE WHERE chat_id = $1")
            .bind(chat_id)
            .execute(&mut *tx)
            .await?;

        let updated = if row.chat_id == chat_id {
            sqlx::query_as::<_, StickerPackRow>(
                r#"
                UPDATE sticker_packs
                SET owner_user_id = $2,
                    pack_title = $3,
                    sticker_count = $4,
                    is_active = TRUE,
                    is_deleted = FALSE,
                    owner_unreachable = FALSE
                WHERE id = $1
                RETURNING id, chat_id, pack_index, owner_user_id, pack_name, pack_title,
                          sticker_count, is_active, is_deleted, owner_unreachable
                "#,
            )
            .bind(row.id)
            .bind(owner_user_id)
            .bind(pack_title)
            .bind(sticker_count.max(0))
            .fetch_one(&mut *tx)
            .await?
        } else {
            // Re-attaching a previously deleted pack row to this chat with a fresh pack_index
            let next_idx = sqlx::query_scalar::<_, i32>(
                "SELECT (COALESCE(MAX(pack_index), 0) + 1)::INTEGER FROM sticker_packs WHERE chat_id = $1",
            )
            .bind(chat_id)
            .fetch_one(&mut *tx)
            .await?;
            sqlx::query_as::<_, StickerPackRow>(
                r#"
                UPDATE sticker_packs
                SET chat_id = $2,
                    pack_index = $3,
                    owner_user_id = $4,
                    pack_title = $5,
                    sticker_count = $6,
                    is_active = TRUE,
                    is_deleted = FALSE,
                    owner_unreachable = FALSE
                WHERE id = $1
                RETURNING id, chat_id, pack_index, owner_user_id, pack_name, pack_title,
                          sticker_count, is_active, is_deleted, owner_unreachable
                "#,
            )
            .bind(row.id)
            .bind(chat_id)
            .bind(next_idx)
            .bind(owner_user_id)
            .bind(pack_title)
            .bind(sticker_count.max(0))
            .fetch_one(&mut *tx)
            .await?
        };
        tx.commit().await?;
        return Ok(LinkPackOutcome::Reactivated(updated));
    }

    sqlx::query("UPDATE sticker_packs SET is_active = FALSE WHERE chat_id = $1")
        .bind(chat_id)
        .execute(&mut *tx)
        .await?;
    let next_idx = sqlx::query_scalar::<_, i32>(
        "SELECT (COALESCE(MAX(pack_index), 0) + 1)::INTEGER FROM sticker_packs WHERE chat_id = $1",
    )
    .bind(chat_id)
    .fetch_one(&mut *tx)
    .await?;

    let inserted = sqlx::query_as::<_, StickerPackRow>(
        r#"
        INSERT INTO sticker_packs (
            chat_id, pack_index, owner_user_id, pack_name, pack_title,
            sticker_count, is_active, is_deleted, owner_unreachable
        )
        VALUES ($1, $2, $3, $4, $5, $6, TRUE, FALSE, FALSE)
        RETURNING id, chat_id, pack_index, owner_user_id, pack_name, pack_title,
                  sticker_count, is_active, is_deleted, owner_unreachable
        "#,
    )
    .bind(chat_id)
    .bind(next_idx)
    .bind(owner_user_id)
    .bind(pack_name)
    .bind(pack_title)
    .bind(sticker_count.max(0))
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(LinkPackOutcome::Linked(inserted))
}

#[allow(clippy::too_many_arguments)]
pub async fn record_pack_item(
    pool: &PgPool,
    pack_id: i64,
    sticker_file_id: &str,
    sticker_file_unique_id: &str,
    source_chat_id: i64,
    source_message_id: Option<i32>,
    added_by_user_id: i64,
    exact_count: Option<i32>,
) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        r#"
        INSERT INTO sticker_pack_items (
            pack_id, sticker_file_id, sticker_file_unique_id,
            source_chat_id, source_message_id, added_by_user_id
        )
        VALUES ($1, $2, $3, $4, $5, $6)
        "#,
    )
    .bind(pack_id)
    .bind(sticker_file_id)
    .bind(sticker_file_unique_id)
    .bind(source_chat_id)
    .bind(source_message_id)
    .bind(added_by_user_id)
    .execute(&mut *tx)
    .await?;

    if let Some(cnt) = exact_count {
        sqlx::query(
            "UPDATE sticker_packs SET sticker_count = $2, owner_unreachable = FALSE WHERE id = $1",
        )
        .bind(pack_id)
        .bind(cnt.max(0))
        .execute(&mut *tx)
        .await?;
    } else {
        sqlx::query(
            "UPDATE sticker_packs SET sticker_count = sticker_count + 1, owner_unreachable = FALSE WHERE id = $1",
        )
        .bind(pack_id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn sync_pack_state(
    pool: &PgPool,
    pack_id: i64,
    sticker_count: i32,
    pack_title: Option<&str>,
) -> AppResult<()> {
    if let Some(title) = pack_title {
        sqlx::query(
            "UPDATE sticker_packs SET sticker_count = $2, pack_title = $3, is_deleted = FALSE WHERE id = $1",
        )
        .bind(pack_id)
        .bind(sticker_count.max(0))
        .bind(title)
        .execute(pool)
        .await?;
    } else {
        sqlx::query(
            "UPDATE sticker_packs SET sticker_count = $2, is_deleted = FALSE WHERE id = $1",
        )
        .bind(pack_id)
        .bind(sticker_count.max(0))
        .execute(pool)
        .await?;
    }
    Ok(())
}

pub async fn rename_pack(pool: &PgPool, pack_id: i64, new_title: &str) -> AppResult<()> {
    sqlx::query("UPDATE sticker_packs SET pack_title = $2 WHERE id = $1")
        .bind(pack_id)
        .bind(new_title)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn update_pack_owner(pool: &PgPool, pack_id: i64, owner_user_id: i64) -> AppResult<()> {
    sqlx::query(
        "UPDATE sticker_packs SET owner_user_id = $2, owner_unreachable = FALSE WHERE id = $1",
    )
    .bind(pack_id)
    .bind(owner_user_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn set_active_pack(pool: &PgPool, chat_id: i64, pack_id: i64) -> AppResult<bool> {
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE sticker_packs SET is_active = FALSE WHERE chat_id = $1")
        .bind(chat_id)
        .execute(&mut *tx)
        .await?;
    let res = sqlx::query(
        "UPDATE sticker_packs SET is_active = TRUE WHERE id = $1 AND chat_id = $2 AND is_deleted = FALSE",
    )
    .bind(pack_id)
    .bind(chat_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(res.rows_affected() > 0)
}

pub async fn remove_pack_item(
    pool: &PgPool,
    pack_id: i64,
    sticker_file_unique_id: &str,
    exact_count: Option<i32>,
) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    let res = sqlx::query(
        "DELETE FROM sticker_pack_items WHERE pack_id = $1 AND sticker_file_unique_id = $2",
    )
    .bind(pack_id)
    .bind(sticker_file_unique_id)
    .execute(&mut *tx)
    .await?;

    if let Some(cnt) = exact_count {
        sqlx::query("UPDATE sticker_packs SET sticker_count = $2 WHERE id = $1")
            .bind(pack_id)
            .bind(cnt.max(0))
            .execute(&mut *tx)
            .await?;
    } else if res.rows_affected() > 0 {
        sqlx::query(
            "UPDATE sticker_packs SET sticker_count = GREATEST(sticker_count - 1, 0) WHERE id = $1",
        )
        .bind(pack_id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn mark_pack_deleted(pool: &PgPool, pack_id: i64) -> AppResult<()> {
    sqlx::query("UPDATE sticker_packs SET is_deleted = TRUE, is_active = FALSE WHERE id = $1")
        .bind(pack_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn mark_pack_owner_unreachable(pool: &PgPool, pack_id: i64) -> AppResult<()> {
    sqlx::query("UPDATE sticker_packs SET owner_unreachable = TRUE WHERE id = $1")
        .bind(pack_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Record one sticker send in a group for usage-based top stickers (`/qtop` / `/stickertop`).
#[allow(clippy::too_many_arguments)]
pub async fn record_sticker_usage(
    pool: &PgPool,
    chat_id: i64,
    file_unique_id: &str,
    file_id: &str,
    set_name: Option<&str>,
    emoji: Option<&str>,
    is_animated: bool,
    is_video: bool,
) -> AppResult<()> {
    sqlx::query(
        r#"
        INSERT INTO sticker_usage (
            chat_id, file_unique_id, file_id, set_name, emoji,
            is_animated, is_video, use_count, last_used_at
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, 1, NOW())
        ON CONFLICT (chat_id, file_unique_id) DO UPDATE SET
            file_id = EXCLUDED.file_id,
            set_name = COALESCE(EXCLUDED.set_name, sticker_usage.set_name),
            emoji = COALESCE(EXCLUDED.emoji, sticker_usage.emoji),
            use_count = sticker_usage.use_count + 1,
            last_used_at = NOW()
        "#,
    )
    .bind(chat_id)
    .bind(file_unique_id)
    .bind(file_id)
    .bind(set_name)
    .bind(emoji)
    .bind(is_animated)
    .bind(is_video)
    .execute(pool)
    .await?;
    Ok(())
}

/// Fetch top stickers in a chat strictly ranked by usage count (no ratings).
/// Supports optional time window (`since`) and optional filter restricting to this chat's own stickerpacks.
pub async fn get_top_used_stickers(
    pool: &PgPool,
    chat_id: i64,
    since: Option<DateTime<Utc>>,
    pack_only: bool,
    limit: i64,
) -> AppResult<Vec<StickerUsageRow>> {
    let limit = limit.clamp(1, 25);
    let rows = match (since, pack_only) {
        (None, false) => {
            sqlx::query_as::<_, StickerUsageRow>(
                r#"
                SELECT file_unique_id, file_id, set_name, emoji, use_count
                FROM sticker_usage
                WHERE chat_id = $1
                ORDER BY use_count DESC, last_used_at DESC
                LIMIT $2
                "#,
            )
            .bind(chat_id)
            .bind(limit)
            .fetch_all(pool)
            .await?
        }
        (None, true) => {
            sqlx::query_as::<_, StickerUsageRow>(
                r#"
                SELECT su.file_unique_id, su.file_id, su.set_name, su.emoji, su.use_count
                FROM sticker_usage su
                JOIN sticker_packs sp
                  ON sp.chat_id = su.chat_id
                 AND sp.is_deleted = FALSE
                 AND LOWER(sp.pack_name) = LOWER(su.set_name)
                WHERE su.chat_id = $1
                ORDER BY su.use_count DESC, su.last_used_at DESC
                LIMIT $2
                "#,
            )
            .bind(chat_id)
            .bind(limit)
            .fetch_all(pool)
            .await?
        }
        (Some(since_dt), false) => {
            sqlx::query_as::<_, StickerUsageRow>(
                r#"
                WITH windowed AS (
                    SELECT m.file_unique_id,
                           COUNT(*)::BIGINT AS cnt,
                           MAX(m.created_at) AS last_at
                    FROM messages m
                    WHERE m.chat_id = $1
                      AND m.media_type = 'sticker'
                      AND m.file_unique_id IS NOT NULL
                      AND m.created_at >= $2
                    GROUP BY m.file_unique_id
                )
                SELECT w.file_unique_id,
                       COALESCE(su.file_id, '') AS file_id,
                       su.set_name,
                       su.emoji,
                       w.cnt AS use_count
                FROM windowed w
                JOIN sticker_usage su
                  ON su.chat_id = $1 AND su.file_unique_id = w.file_unique_id
                ORDER BY w.cnt DESC, w.last_at DESC
                LIMIT $3
                "#,
            )
            .bind(chat_id)
            .bind(since_dt)
            .bind(limit)
            .fetch_all(pool)
            .await?
        }
        (Some(since_dt), true) => {
            sqlx::query_as::<_, StickerUsageRow>(
                r#"
                WITH windowed AS (
                    SELECT m.file_unique_id,
                           COUNT(*)::BIGINT AS cnt,
                           MAX(m.created_at) AS last_at
                    FROM messages m
                    WHERE m.chat_id = $1
                      AND m.media_type = 'sticker'
                      AND m.file_unique_id IS NOT NULL
                      AND m.created_at >= $2
                    GROUP BY m.file_unique_id
                )
                SELECT w.file_unique_id,
                       su.file_id,
                       su.set_name,
                       su.emoji,
                       w.cnt AS use_count
                FROM windowed w
                JOIN sticker_usage su
                  ON su.chat_id = $1 AND su.file_unique_id = w.file_unique_id
                JOIN sticker_packs sp
                  ON sp.chat_id = su.chat_id
                 AND sp.is_deleted = FALSE
                 AND LOWER(sp.pack_name) = LOWER(su.set_name)
                ORDER BY w.cnt DESC, w.last_at DESC
                LIMIT $3
                "#,
            )
            .bind(chat_id)
            .bind(since_dt)
            .bind(limit)
            .fetch_all(pool)
            .await?
        }
    };
    Ok(rows)
}

/// Top sticker packs used in a chat (aggregated from `sticker_usage` by `set_name`).
pub async fn get_top_used_packs(
    pool: &PgPool,
    chat_id: i64,
    limit: i64,
) -> AppResult<Vec<TopPackUsageRow>> {
    let rows = sqlx::query_as::<_, TopPackUsageRow>(
        r#"
        SELECT set_name,
               SUM(use_count)::BIGINT AS total_uses,
               COUNT(*)::BIGINT AS unique_stickers
        FROM sticker_usage
        WHERE chat_id = $1 AND set_name IS NOT NULL AND set_name <> ''
        GROUP BY set_name
        ORDER BY total_uses DESC, unique_stickers DESC
        LIMIT $2
        "#,
    )
    .bind(chat_id)
    .bind(limit.clamp(1, 15))
    .fetch_all(pool)
    .await?;
    Ok(rows)
}
