use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};

use crate::error::AppResult;

#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct UserRow {
    pub user_id: i64,
    pub username: Option<String>,
    pub first_name: String,
    pub last_name: Option<String>,
    pub is_bot: bool,
}

impl UserRow {
    pub fn display_name(&self) -> String {
        match &self.last_name {
            Some(last) if !last.trim().is_empty() => format!("{} {}", self.first_name, last),
            _ => self.first_name.clone(),
        }
    }

    pub fn mention_label(&self) -> String {
        match &self.username {
            Some(u) if !u.trim().is_empty() => format!("@{u}"),
            _ => self.display_name(),
        }
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct ChatMemberRow {
    pub chat_id: i64,
    pub user_id: i64,
    pub is_tg_admin: bool,
    pub tg_admin_title: Option<String>,
    pub admin_checked_at: Option<DateTime<Utc>>,
    pub rating_muted: bool,
}

#[derive(Debug, Clone, FromRow)]
pub struct ArchivedMessage {
    pub id: i64,
    pub chat_id: i64,
    pub message_id: i32,
    pub message_thread_id: Option<i32>,
    pub user_id: Option<i64>,
    pub sender_chat_id: Option<i64>,
    pub sender_name_cache: Option<String>,
    pub reply_to_message_id: Option<i32>,
    pub forward_origin: Option<serde_json::Value>,
    pub text: Option<String>,
    pub entities: Option<serde_json::Value>,
    pub media_type: String,
    pub file_id: Option<String>,
    pub file_unique_id: Option<String>,
    pub is_topic_message: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewMessage<'a> {
    pub chat_id: i64,
    pub message_id: i32,
    pub message_thread_id: Option<i32>,
    pub user_id: Option<i64>,
    pub sender_chat_id: Option<i64>,
    pub sender_name_cache: Option<&'a str>,
    pub reply_to_message_id: Option<i32>,
    pub forward_origin: Option<serde_json::Value>,
    pub text: Option<&'a str>,
    pub entities: Option<serde_json::Value>,
    pub media_type: &'a str,
    pub file_id: Option<&'a str>,
    pub file_unique_id: Option<&'a str>,
    pub is_topic_message: bool,
    pub created_at: DateTime<Utc>,
}

pub async fn upsert_chat(
    pool: &PgPool,
    chat_id: i64,
    chat_type: &str,
    title: Option<&str>,
    username: Option<&str>,
    is_forum: bool,
) -> AppResult<()> {
    sqlx::query(
        r#"
        INSERT INTO chats (chat_id, chat_type, title, username, is_forum, updated_at)
        VALUES ($1, $2, $3, $4, $5, NOW())
        ON CONFLICT (chat_id) DO UPDATE SET
            chat_type = EXCLUDED.chat_type,
            title = COALESCE(EXCLUDED.title, chats.title),
            username = COALESCE(EXCLUDED.username, chats.username),
            is_forum = EXCLUDED.is_forum,
            updated_at = NOW()
        "#,
    )
    .bind(chat_id)
    .bind(chat_type)
    .bind(title)
    .bind(username)
    .bind(is_forum)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn upsert_user(
    pool: &PgPool,
    user_id: i64,
    username: Option<&str>,
    first_name: &str,
    last_name: Option<&str>,
    is_bot: bool,
) -> AppResult<()> {
    sqlx::query(
        r#"
        INSERT INTO users (user_id, username, first_name, last_name, is_bot, updated_at)
        VALUES ($1, $2, $3, $4, $5, NOW())
        ON CONFLICT (user_id) DO UPDATE SET
            username = EXCLUDED.username,
            first_name = EXCLUDED.first_name,
            last_name = EXCLUDED.last_name,
            is_bot = EXCLUDED.is_bot,
            updated_at = NOW()
        "#,
    )
    .bind(user_id)
    .bind(username)
    .bind(first_name)
    .bind(last_name)
    .bind(is_bot)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn touch_chat_member(pool: &PgPool, chat_id: i64, user_id: i64) -> AppResult<()> {
    sqlx::query(
        r#"
        INSERT INTO chat_members (chat_id, user_id, last_seen_at)
        VALUES ($1, $2, NOW())
        ON CONFLICT (chat_id, user_id) DO UPDATE SET
            last_seen_at = NOW()
        "#,
    )
    .bind(chat_id)
    .bind(user_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn update_member_admin_info(
    pool: &PgPool,
    chat_id: i64,
    user_id: i64,
    is_admin: bool,
    title: Option<&str>,
) -> AppResult<()> {
    sqlx::query(
        r#"
        INSERT INTO chat_members (chat_id, user_id, is_tg_admin, tg_admin_title, admin_checked_at, last_seen_at)
        VALUES ($1, $2, $3, $4, NOW(), NOW())
        ON CONFLICT (chat_id, user_id) DO UPDATE SET
            is_tg_admin = EXCLUDED.is_tg_admin,
            tg_admin_title = EXCLUDED.tg_admin_title,
            admin_checked_at = NOW()
        "#,
    )
    .bind(chat_id)
    .bind(user_id)
    .bind(is_admin)
    .bind(title)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn get_chat_member(
    pool: &PgPool,
    chat_id: i64,
    user_id: i64,
) -> AppResult<Option<ChatMemberRow>> {
    let row = sqlx::query_as::<_, ChatMemberRow>(
        r#"
        SELECT chat_id, user_id, is_tg_admin, tg_admin_title, admin_checked_at, rating_muted
        FROM chat_members
        WHERE chat_id = $1 AND user_id = $2
        "#,
    )
    .bind(chat_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn insert_message(pool: &PgPool, msg: &NewMessage<'_>) -> AppResult<()> {
    sqlx::query(
        r#"
        INSERT INTO messages (
            chat_id, message_id, message_thread_id, user_id, sender_chat_id,
            sender_name_cache, reply_to_message_id, forward_origin, text,
            entities, media_type, file_id, file_unique_id, is_topic_message, created_at
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
        ON CONFLICT (chat_id, message_id) DO UPDATE SET
            text = COALESCE(EXCLUDED.text, messages.text),
            entities = COALESCE(EXCLUDED.entities, messages.entities),
            file_id = COALESCE(EXCLUDED.file_id, messages.file_id)
        "#,
    )
    .bind(msg.chat_id)
    .bind(msg.message_id)
    .bind(msg.message_thread_id)
    .bind(msg.user_id)
    .bind(msg.sender_chat_id)
    .bind(msg.sender_name_cache)
    .bind(msg.reply_to_message_id)
    .bind(&msg.forward_origin)
    .bind(msg.text)
    .bind(&msg.entities)
    .bind(msg.media_type)
    .bind(msg.file_id)
    .bind(msg.file_unique_id)
    .bind(msg.is_topic_message)
    .bind(msg.created_at)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn get_message(
    pool: &PgPool,
    chat_id: i64,
    message_id: i32,
) -> AppResult<Option<ArchivedMessage>> {
    let row = sqlx::query_as::<_, ArchivedMessage>(
        r#"
        SELECT id, chat_id, message_id, message_thread_id, user_id, sender_chat_id,
               sender_name_cache, reply_to_message_id, forward_origin, text, entities,
               media_type, file_id, file_unique_id, is_topic_message, created_at
        FROM messages
        WHERE chat_id = $1 AND message_id = $2
        "#,
    )
    .bind(chat_id)
    .bind(message_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn get_messages_forward(
    pool: &PgPool,
    chat_id: i64,
    start_message_id: i32,
    filter_by_thread: bool,
    thread_id: Option<i32>,
    limit: i64,
) -> AppResult<Vec<ArchivedMessage>> {
    let rows = sqlx::query_as::<_, ArchivedMessage>(
        r#"
        SELECT id, chat_id, message_id, message_thread_id, user_id, sender_chat_id,
               sender_name_cache, reply_to_message_id, forward_origin, text, entities,
               media_type, file_id, file_unique_id, is_topic_message, created_at
        FROM messages
        WHERE chat_id = $1
          AND message_id >= $2
          AND (NOT $3::BOOLEAN OR message_thread_id IS NOT DISTINCT FROM $4)
        ORDER BY message_id ASC
        LIMIT $5
        "#,
    )
    .bind(chat_id)
    .bind(start_message_id)
    .bind(filter_by_thread)
    .bind(thread_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn get_messages_backward(
    pool: &PgPool,
    chat_id: i64,
    end_message_id: i32,
    filter_by_thread: bool,
    thread_id: Option<i32>,
    limit: i64,
) -> AppResult<Vec<ArchivedMessage>> {
    let mut rows = sqlx::query_as::<_, ArchivedMessage>(
        r#"
        SELECT id, chat_id, message_id, message_thread_id, user_id, sender_chat_id,
               sender_name_cache, reply_to_message_id, forward_origin, text, entities,
               media_type, file_id, file_unique_id, is_topic_message, created_at
        FROM messages
        WHERE chat_id = $1
          AND message_id <= $2
          AND (NOT $3::BOOLEAN OR message_thread_id IS NOT DISTINCT FROM $4)
        ORDER BY message_id DESC
        LIMIT $5
        "#,
    )
    .bind(chat_id)
    .bind(end_message_id)
    .bind(filter_by_thread)
    .bind(thread_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    rows.reverse();
    Ok(rows)
}

#[derive(Debug, Clone, FromRow)]
pub struct HotThreadRow {
    pub root_message_id: i32,
    pub thread_id: Option<i32>,
    pub root_text: Option<String>,
    pub reply_count: i64,
    pub unique_authors: i64,
    pub created_at: DateTime<Utc>,
    pub latest_at: DateTime<Utc>,
}

/// Resolve top discussed reply threads over `[since, now]` directly inside PostgreSQL
/// using `WITH RECURSIVE` over the covering index `idx_messages_chat_created`.
pub async fn get_hot_threads_24h(
    pool: &PgPool,
    chat_id: i64,
    since: DateTime<Utc>,
    limit: i64,
) -> AppResult<Vec<HotThreadRow>> {
    let rows = sqlx::query_as::<_, HotThreadRow>(
        r#"
        WITH RECURSIVE recent AS (
            SELECT message_id, reply_to_message_id, message_thread_id, user_id, is_topic_message, created_at
            FROM messages
            WHERE chat_id = $1 AND created_at >= $2
            ORDER BY created_at DESC
            LIMIT 10000
        ),
        walk AS (
            SELECT
                r.message_id AS leaf_msg_id,
                r.user_id AS leaf_user_id,
                r.created_at AS leaf_created_at,
                r.reply_to_message_id AS curr_id,
                1 AS depth,
                ARRAY[r.message_id, r.reply_to_message_id] AS path
            FROM recent r
            WHERE r.reply_to_message_id IS NOT NULL
              AND NOT (r.is_topic_message AND r.reply_to_message_id = r.message_thread_id)
            UNION ALL
            SELECT
                w.leaf_msg_id,
                w.leaf_user_id,
                w.leaf_created_at,
                p.reply_to_message_id AS curr_id,
                w.depth + 1 AS depth,
                w.path || p.reply_to_message_id AS path
            FROM walk w
            JOIN messages p
              ON p.chat_id = $1 AND p.message_id = w.curr_id
            WHERE w.depth < 50
              AND p.reply_to_message_id IS NOT NULL
              AND NOT (p.is_topic_message AND p.reply_to_message_id = p.message_thread_id)
              AND NOT (p.reply_to_message_id = ANY(w.path))
        ),
        roots AS (
            SELECT DISTINCT ON (leaf_msg_id)
                leaf_msg_id,
                leaf_user_id,
                leaf_created_at,
                curr_id AS root_message_id
            FROM walk
            ORDER BY leaf_msg_id, depth DESC
        ),
        agg AS (
            SELECT
                root_message_id,
                COUNT(*)::BIGINT AS reply_count,
                COUNT(DISTINCT leaf_user_id)::BIGINT AS unique_authors,
                MAX(leaf_created_at) AS latest_at
            FROM roots
            GROUP BY root_message_id
            ORDER BY reply_count DESC, unique_authors DESC, latest_at DESC
            LIMIT $3
        )
        SELECT
            a.root_message_id,
            root.message_thread_id AS thread_id,
            LEFT(root.text, 160) AS root_text,
            a.reply_count,
            a.unique_authors,
            COALESCE(root.created_at, a.latest_at) AS created_at,
            a.latest_at
        FROM agg a
        LEFT JOIN messages root
          ON root.chat_id = $1 AND root.message_id = a.root_message_id
        ORDER BY a.reply_count DESC, a.unique_authors DESC, a.latest_at DESC
        "#,
    )
    .bind(chat_id)
    .bind(since)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn get_recent_messages(
    pool: &PgPool,
    chat_id: i64,
    since: DateTime<Utc>,
    limit: i64,
) -> AppResult<Vec<ArchivedMessage>> {
    let rows = sqlx::query_as::<_, ArchivedMessage>(
        r#"
        SELECT id, chat_id, message_id, message_thread_id, user_id, sender_chat_id,
               sender_name_cache, reply_to_message_id, forward_origin, text, entities,
               media_type, file_id, file_unique_id, is_topic_message, created_at
        FROM messages
        WHERE chat_id = $1 AND created_at >= $2
        ORDER BY message_id ASC
        LIMIT $3
        "#,
    )
    .bind(chat_id)
    .bind(since)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn get_messages_by_ids(
    pool: &PgPool,
    chat_id: i64,
    ids: &[i32],
) -> AppResult<Vec<ArchivedMessage>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query_as::<_, ArchivedMessage>(
        r#"
        SELECT id, chat_id, message_id, message_thread_id, user_id, sender_chat_id,
               sender_name_cache, reply_to_message_id, forward_origin, text, entities,
               media_type, file_id, file_unique_id, is_topic_message, created_at
        FROM messages
        WHERE chat_id = $1 AND message_id = ANY($2)
        "#,
    )
    .bind(chat_id)
    .bind(ids)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn get_user(pool: &PgPool, user_id: i64) -> AppResult<Option<UserRow>> {
    let row = sqlx::query_as::<_, UserRow>(
        r#"
        SELECT user_id, username, first_name, last_name, is_bot
        FROM users
        WHERE user_id = $1
        "#,
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn get_users_map(pool: &PgPool, user_ids: &[i64]) -> AppResult<HashMap<i64, UserRow>> {
    if user_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = sqlx::query_as::<_, UserRow>(
        r#"
        SELECT user_id, username, first_name, last_name, is_bot
        FROM users
        WHERE user_id = ANY($1)
        "#,
    )
    .bind(user_ids)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|u| (u.user_id, u)).collect())
}

pub async fn get_chat_title(pool: &PgPool, chat_id: i64) -> AppResult<Option<String>> {
    let title =
        sqlx::query_scalar::<_, Option<String>>("SELECT title FROM chats WHERE chat_id = $1")
            .bind(chat_id)
            .fetch_optional(pool)
            .await?
            .flatten();
    Ok(title)
}
