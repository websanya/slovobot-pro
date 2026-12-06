use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool};

use crate::error::AppResult;

#[derive(Debug, Clone, Default)]
pub struct CounterIncrement {
    pub word_count: i64,
    pub char_count: i64,
    pub emoji_count: i64,
    pub is_command: bool,
    pub media_type: String,
    pub is_reply: bool,
    pub is_forward: bool,
}

#[derive(Debug, Clone, FromRow)]
pub struct WordCount {
    pub word: String,
    pub cnt: i64,
}

#[derive(Debug, Clone)]
pub struct ChatStatSummary {
    pub title: String,
    pub total_messages: i64,
    pub stickers: i64,
    pub gifs: i64,
    pub videos: i64,
    pub photos: i64,
    pub voices: i64,
    pub files: i64,
    pub activity_rank: i64,
    pub tracking_days: i64,
}

#[derive(Debug, Clone)]
pub struct UserChatStatSummary {
    pub user_messages: i64,
    pub chat_messages: i64,
    pub stickers: i64,
    pub chat_stickers: i64,
    pub photos: i64,
    pub chat_photos: i64,
    pub gifs: i64,
    pub chat_gifs: i64,
    pub videos: i64,
    pub chat_videos: i64,
    pub voices: i64,
    pub chat_voices: i64,
    pub files: i64,
    pub chat_files: i64,
    pub commands: i64,
    pub chat_commands: i64,
    pub lexicon_size: i64,
    pub top_words: Vec<WordCount>,
}

#[derive(Debug, Clone)]
pub struct UserGlobalStatSummary {
    pub total_messages: i64,
    pub total_words: i64,
    pub total_emojis: i64,
    pub lexicon_size: i64,
    pub common_chats: i64,
    pub top_words: Vec<WordCount>,
}

pub async fn record_message_analytics(
    pool: &PgPool,
    chat_id: i64,
    user_id: i64,
    inc: &CounterIncrement,
    tokens: &BTreeMap<String, i64>,
    msg_time: DateTime<Utc>,
) -> AppResult<()> {
    let mut tx = pool.begin().await?;

    let photo = i64::from(inc.media_type == "photo");
    let video = i64::from(inc.media_type == "video");
    let voice = i64::from(inc.media_type == "voice");
    let video_note = i64::from(inc.media_type == "video_note");
    let sticker = i64::from(inc.media_type == "sticker");
    let gif = i64::from(inc.media_type == "animation");
    let doc = i64::from(inc.media_type == "document" || inc.media_type == "audio");
    let cmd = i64::from(inc.is_command);
    let reply = i64::from(inc.is_reply);
    let forward = i64::from(inc.is_forward);

    sqlx::query(
        r#"
        INSERT INTO user_chat_counters (
            chat_id, user_id, msg_count, word_count, char_count, emoji_count, command_count,
            photo_count, video_count, voice_count, video_note_count, sticker_count, gif_count,
            doc_count, reply_count, forward_count, last_msg_at
        )
        VALUES ($1, $2, 1, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)
        ON CONFLICT (chat_id, user_id) DO UPDATE SET
            msg_count = user_chat_counters.msg_count + 1,
            word_count = user_chat_counters.word_count + EXCLUDED.word_count,
            char_count = user_chat_counters.char_count + EXCLUDED.char_count,
            emoji_count = user_chat_counters.emoji_count + EXCLUDED.emoji_count,
            command_count = user_chat_counters.command_count + EXCLUDED.command_count,
            photo_count = user_chat_counters.photo_count + EXCLUDED.photo_count,
            video_count = user_chat_counters.video_count + EXCLUDED.video_count,
            voice_count = user_chat_counters.voice_count + EXCLUDED.voice_count,
            video_note_count = user_chat_counters.video_note_count + EXCLUDED.video_note_count,
            sticker_count = user_chat_counters.sticker_count + EXCLUDED.sticker_count,
            gif_count = user_chat_counters.gif_count + EXCLUDED.gif_count,
            doc_count = user_chat_counters.doc_count + EXCLUDED.doc_count,
            reply_count = user_chat_counters.reply_count + EXCLUDED.reply_count,
            forward_count = user_chat_counters.forward_count + EXCLUDED.forward_count,
            last_msg_at = GREATEST(user_chat_counters.last_msg_at, EXCLUDED.last_msg_at)
        "#,
    )
    .bind(chat_id)
    .bind(user_id)
    .bind(inc.word_count)
    .bind(inc.char_count)
    .bind(inc.emoji_count)
    .bind(cmd)
    .bind(photo)
    .bind(video)
    .bind(voice)
    .bind(video_note)
    .bind(sticker)
    .bind(gif)
    .bind(doc)
    .bind(reply)
    .bind(forward)
    .bind(msg_time)
    .execute(&mut *tx)
    .await?;

    if !tokens.is_empty() {
        // BTreeMap guarantees sorted key order across all concurrent transactions -> prevents PG 40P01 deadlocks.
        let words: Vec<String> = tokens.keys().cloned().collect();
        let counts: Vec<i64> = tokens.values().copied().collect();

        sqlx::query(
            r#"
            INSERT INTO word_stats (chat_id, user_id, word, cnt, last_used_at)
            SELECT $1, $2, t.w, t.c, $5
            FROM UNNEST($3::text[], $4::bigint[]) AS t(w, c)
            ORDER BY t.w
            ON CONFLICT (chat_id, user_id, word) DO UPDATE SET
                cnt = word_stats.cnt + EXCLUDED.cnt,
                last_used_at = GREATEST(word_stats.last_used_at, EXCLUDED.last_used_at)
            "#,
        )
        .bind(chat_id)
        .bind(user_id)
        .bind(&words)
        .bind(&counts)
        .bind(msg_time)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            r#"
            INSERT INTO chat_word_stats (chat_id, word, cnt)
            SELECT $1, t.w, t.c
            FROM UNNEST($2::text[], $3::bigint[]) AS t(w, c)
            ORDER BY t.w
            ON CONFLICT (chat_id, word) DO UPDATE SET
                cnt = chat_word_stats.cnt + EXCLUDED.cnt
            "#,
        )
        .bind(chat_id)
        .bind(&words)
        .bind(&counts)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            r#"
            INSERT INTO user_word_stats (user_id, word, cnt)
            SELECT $1, t.w, t.c
            FROM UNNEST($2::text[], $3::bigint[]) AS t(w, c)
            ORDER BY t.w
            ON CONFLICT (user_id, word) DO UPDATE SET
                cnt = user_word_stats.cnt + EXCLUDED.cnt
            "#,
        )
        .bind(user_id)
        .bind(&words)
        .bind(&counts)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            r#"
            INSERT INTO global_word_stats (word, cnt)
            SELECT t.w, t.c
            FROM UNNEST($1::text[], $2::bigint[]) AS t(w, c)
            ORDER BY t.w
            ON CONFLICT (word) DO UPDATE SET
                cnt = global_word_stats.cnt + EXCLUDED.cnt
            "#,
        )
        .bind(&words)
        .bind(&counts)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(())
}

#[derive(FromRow)]
struct ChatTotalsRow {
    msgs: i64,
    stickers: i64,
    gifs: i64,
    videos: i64,
    photos: i64,
    voices: i64,
    files: i64,
    commands: i64,
}

pub async fn get_chat_stats(pool: &PgPool, chat_id: i64) -> AppResult<ChatStatSummary> {
    let title =
        sqlx::query_scalar::<_, Option<String>>("SELECT title FROM chats WHERE chat_id = $1")
            .bind(chat_id)
            .fetch_optional(pool)
            .await?
            .flatten()
            .unwrap_or_else(|| "Этот чат".to_owned());

    let totals = sqlx::query_as::<_, ChatTotalsRow>(
        r#"
        SELECT
            COALESCE(SUM(msg_count), 0)::BIGINT AS msgs,
            COALESCE(SUM(sticker_count), 0)::BIGINT AS stickers,
            COALESCE(SUM(gif_count), 0)::BIGINT AS gifs,
            COALESCE(SUM(video_count + video_note_count), 0)::BIGINT AS videos,
            COALESCE(SUM(photo_count), 0)::BIGINT AS photos,
            COALESCE(SUM(voice_count), 0)::BIGINT AS voices,
            COALESCE(SUM(doc_count), 0)::BIGINT AS files,
            COALESCE(SUM(command_count), 0)::BIGINT AS commands
        FROM user_chat_counters
        WHERE chat_id = $1
        "#,
    )
    .bind(chat_id)
    .fetch_one(pool)
    .await?;

    let rank = sqlx::query_scalar::<_, i64>(
        r#"
        WITH ranked AS (
            SELECT chat_id, RANK() OVER (ORDER BY SUM(msg_count) DESC)::BIGINT AS rnk
            FROM user_chat_counters
            WHERE chat_id < 0
            GROUP BY chat_id
        )
        SELECT COALESCE((SELECT rnk FROM ranked WHERE chat_id = $1), 1)
        "#,
    )
    .bind(chat_id)
    .fetch_one(pool)
    .await?;

    let first_seen = sqlx::query_scalar::<_, Option<DateTime<Utc>>>(
        "SELECT COALESCE(MIN(created_at), (SELECT created_at FROM chats WHERE chat_id = $1)) FROM messages WHERE chat_id = $1",
    )
    .bind(chat_id)
    .fetch_one(pool)
    .await?;

    let tracking_days = first_seen
        .map(|ts| ((Utc::now() - ts).num_days()).max(1))
        .unwrap_or(1);

    Ok(ChatStatSummary {
        title,
        total_messages: totals.msgs,
        stickers: totals.stickers,
        gifs: totals.gifs,
        videos: totals.videos,
        photos: totals.photos,
        voices: totals.voices,
        files: totals.files,
        activity_rank: rank,
        tracking_days,
    })
}

pub async fn get_user_chat_stats(
    pool: &PgPool,
    chat_id: i64,
    user_id: i64,
) -> AppResult<Option<UserChatStatSummary>> {
    let user = sqlx::query_as::<_, ChatTotalsRow>(
        r#"
        SELECT
            COALESCE(SUM(msg_count), 0)::BIGINT AS msgs,
            COALESCE(SUM(sticker_count), 0)::BIGINT AS stickers,
            COALESCE(SUM(gif_count), 0)::BIGINT AS gifs,
            COALESCE(SUM(video_count + video_note_count), 0)::BIGINT AS videos,
            COALESCE(SUM(photo_count), 0)::BIGINT AS photos,
            COALESCE(SUM(voice_count), 0)::BIGINT AS voices,
            COALESCE(SUM(doc_count), 0)::BIGINT AS files,
            COALESCE(SUM(command_count), 0)::BIGINT AS commands
        FROM user_chat_counters
        WHERE chat_id = $1 AND user_id = $2
        "#,
    )
    .bind(chat_id)
    .bind(user_id)
    .fetch_one(pool)
    .await?;

    if user.msgs == 0 {
        return Ok(None);
    }

    let chat = sqlx::query_as::<_, ChatTotalsRow>(
        r#"
        SELECT
            COALESCE(SUM(msg_count), 0)::BIGINT AS msgs,
            COALESCE(SUM(sticker_count), 0)::BIGINT AS stickers,
            COALESCE(SUM(gif_count), 0)::BIGINT AS gifs,
            COALESCE(SUM(video_count + video_note_count), 0)::BIGINT AS videos,
            COALESCE(SUM(photo_count), 0)::BIGINT AS photos,
            COALESCE(SUM(voice_count), 0)::BIGINT AS voices,
            COALESCE(SUM(doc_count), 0)::BIGINT AS files,
            COALESCE(SUM(command_count), 0)::BIGINT AS commands
        FROM user_chat_counters
        WHERE chat_id = $1
        "#,
    )
    .bind(chat_id)
    .fetch_one(pool)
    .await?;

    let lexicon_size = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*)::BIGINT FROM word_stats WHERE chat_id = $1 AND user_id = $2",
    )
    .bind(chat_id)
    .bind(user_id)
    .fetch_one(pool)
    .await?;

    let top_words = sqlx::query_as::<_, WordCount>(
        r#"
        SELECT word, cnt
        FROM word_stats
        WHERE chat_id = $1 AND user_id = $2
        ORDER BY cnt DESC, word ASC
        LIMIT 5
        "#,
    )
    .bind(chat_id)
    .bind(user_id)
    .fetch_all(pool)
    .await?;

    Ok(Some(UserChatStatSummary {
        user_messages: user.msgs,
        chat_messages: chat.msgs,
        stickers: user.stickers,
        chat_stickers: chat.stickers,
        photos: user.photos,
        chat_photos: chat.photos,
        gifs: user.gifs,
        chat_gifs: chat.gifs,
        videos: user.videos,
        chat_videos: chat.videos,
        voices: user.voices,
        chat_voices: chat.voices,
        files: user.files,
        chat_files: chat.files,
        commands: user.commands,
        chat_commands: chat.commands,
        lexicon_size,
        top_words,
    }))
}

#[derive(FromRow)]
struct GlobalTotalsRow {
    total_messages: i64,
    total_words: i64,
    total_emojis: i64,
    common_chats: i64,
}

pub async fn get_user_global_stats(
    pool: &PgPool,
    user_id: i64,
) -> AppResult<UserGlobalStatSummary> {
    let totals = sqlx::query_as::<_, GlobalTotalsRow>(
        r#"
        SELECT
            COALESCE(SUM(msg_count), 0)::BIGINT AS total_messages,
            COALESCE(SUM(word_count), 0)::BIGINT AS total_words,
            COALESCE(SUM(emoji_count), 0)::BIGINT AS total_emojis,
            COUNT(*) FILTER (WHERE chat_id < 0)::BIGINT AS common_chats
        FROM user_chat_counters
        WHERE user_id = $1
        "#,
    )
    .bind(user_id)
    .fetch_one(pool)
    .await?;

    let lexicon_size = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*)::BIGINT FROM user_word_stats WHERE user_id = $1",
    )
    .bind(user_id)
    .fetch_one(pool)
    .await?;

    let top_words = get_user_top_words(pool, user_id, 5).await?;

    Ok(UserGlobalStatSummary {
        total_messages: totals.total_messages,
        total_words: totals.total_words,
        total_emojis: totals.total_emojis,
        lexicon_size,
        common_chats: totals.common_chats,
        top_words,
    })
}

pub async fn get_user_top_words(
    pool: &PgPool,
    user_id: i64,
    limit: i64,
) -> AppResult<Vec<WordCount>> {
    let rows = sqlx::query_as::<_, WordCount>(
        r#"
        SELECT word, cnt
        FROM user_word_stats
        WHERE user_id = $1
        ORDER BY cnt DESC, word ASC
        LIMIT $2
        "#,
    )
    .bind(user_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn get_chat_top_words(
    pool: &PgPool,
    chat_id: i64,
    limit: i64,
) -> AppResult<Vec<WordCount>> {
    let rows = sqlx::query_as::<_, WordCount>(
        r#"
        SELECT word, cnt
        FROM chat_word_stats
        WHERE chat_id = $1
        ORDER BY cnt DESC, word ASC
        LIMIT $2
        "#,
    )
    .bind(chat_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}
