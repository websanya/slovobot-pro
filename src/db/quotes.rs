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
        }
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct StickerPackRow {
    pub id: i64,
    pub chat_id: i64,
    pub owner_user_id: i64,
    pub pack_name: String,
    pub pack_title: String,
    pub sticker_count: i32,
    pub is_active: bool,
}

pub async fn get_or_default_settings(
    pool: &PgPool,
    scope_id: i64,
    default_scale: f32,
) -> AppResult<QuoteSettings> {
    let row = sqlx::query_as::<_, QuoteSettings>(
        r#"
        SELECT scope_id, output_format, scale, include_reply, include_media,
               smart_crop, show_role_badge, sticker_emoji, active_pack_id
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
            smart_crop, show_role_badge, sticker_emoji, active_pack_id, updated_at
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, NOW())
        ON CONFLICT (scope_id) DO UPDATE SET
            output_format = EXCLUDED.output_format,
            scale = EXCLUDED.scale,
            include_reply = EXCLUDED.include_reply,
            include_media = EXCLUDED.include_media,
            smart_crop = EXCLUDED.smart_crop,
            show_role_badge = EXCLUDED.show_role_badge,
            sticker_emoji = EXCLUDED.sticker_emoji,
            active_pack_id = EXCLUDED.active_pack_id,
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
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn get_active_pack(pool: &PgPool, chat_id: i64) -> AppResult<Option<StickerPackRow>> {
    let row = sqlx::query_as::<_, StickerPackRow>(
        r#"
        SELECT id, chat_id, owner_user_id, pack_name, pack_title, sticker_count, is_active
        FROM sticker_packs
        WHERE chat_id = $1 AND is_active = TRUE
        ORDER BY id DESC
        LIMIT 1
        "#,
    )
    .bind(chat_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn count_chat_packs(pool: &PgPool, chat_id: i64) -> AppResult<i64> {
    let cnt = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*)::BIGINT FROM sticker_packs WHERE chat_id = $1",
    )
    .bind(chat_id)
    .fetch_one(pool)
    .await?;
    Ok(cnt)
}

pub async fn create_pack_record(
    pool: &PgPool,
    chat_id: i64,
    owner_user_id: i64,
    pack_name: &str,
    pack_title: &str,
) -> AppResult<StickerPackRow> {
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE sticker_packs SET is_active = FALSE WHERE chat_id = $1")
        .bind(chat_id)
        .execute(&mut *tx)
        .await?;

    let row = sqlx::query_as::<_, StickerPackRow>(
        r#"
        INSERT INTO sticker_packs (chat_id, owner_user_id, pack_name, pack_title, sticker_count, is_active)
        VALUES ($1, $2, $3, $4, 1, TRUE)
        RETURNING id, chat_id, owner_user_id, pack_name, pack_title, sticker_count, is_active
        "#,
    )
    .bind(chat_id)
    .bind(owner_user_id)
    .bind(pack_name)
    .bind(pack_title)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row)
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
    increment_count: bool,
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

    if increment_count {
        sqlx::query("UPDATE sticker_packs SET sticker_count = sticker_count + 1 WHERE id = $1")
            .bind(pack_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn is_pack_owned_by_chat(
    pool: &PgPool,
    chat_id: i64,
    pack_name: &str,
) -> AppResult<Option<i64>> {
    let id = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM sticker_packs WHERE chat_id = $1 AND pack_name = $2",
    )
    .bind(chat_id)
    .bind(pack_name)
    .fetch_optional(pool)
    .await?;
    Ok(id)
}

pub async fn remove_pack_item(
    pool: &PgPool,
    pack_id: i64,
    sticker_file_unique_id: &str,
) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    let res = sqlx::query(
        "DELETE FROM sticker_pack_items WHERE pack_id = $1 AND sticker_file_unique_id = $2",
    )
    .bind(pack_id)
    .bind(sticker_file_unique_id)
    .execute(&mut *tx)
    .await?;

    if res.rows_affected() > 0 {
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

pub async fn deactivate_pack(pool: &PgPool, pack_id: i64) -> AppResult<()> {
    sqlx::query("UPDATE sticker_packs SET is_active = FALSE WHERE id = $1")
        .bind(pack_id)
        .execute(pool)
        .await?;
    Ok(())
}
