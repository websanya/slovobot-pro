use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool};

use crate::db::archive::NewMessage;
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

/// Atomically archives a message and updates analytics counters + word stats in a single
/// round-trip multi-CTE under `SET LOCAL synchronous_commit = off`.
/// Returns `true` if the message was newly inserted, `false` on redelivery duplicate.
pub async fn ingest_message_and_analytics(
    pool: &PgPool,
    msg: &NewMessage<'_>,
    user_id_for_stats: Option<i64>,
    inc: &CounterIncrement,
    tokens: &BTreeMap<String, i64>,
) -> AppResult<bool> {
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

    // BTreeMap guarantees sorted key order across all concurrent transactions -> prevents PG 40P01 deadlocks.
    let words: Vec<&str> = tokens.keys().map(String::as_str).collect();
    let counts: Vec<i64> = tokens.values().copied().collect();

    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL synchronous_commit = off")
        .execute(&mut *tx)
        .await?;

    let inserted = sqlx::query_scalar::<_, bool>(
        r#"
        WITH ins AS (
            INSERT INTO messages (
                chat_id, message_id, message_thread_id, user_id, sender_chat_id,
                sender_name_cache, reply_to_message_id, forward_origin, text,
                entities, media_type, file_id, file_unique_id, media_group_id,
                special_payload, is_topic_message, created_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $32, $33, $14, $15)
            ON CONFLICT (chat_id, message_id) DO UPDATE SET
                message_thread_id = EXCLUDED.message_thread_id, user_id = EXCLUDED.user_id,
                sender_chat_id = EXCLUDED.sender_chat_id, sender_name_cache = EXCLUDED.sender_name_cache,
                reply_to_message_id = EXCLUDED.reply_to_message_id, forward_origin = EXCLUDED.forward_origin,
                text = EXCLUDED.text, entities = EXCLUDED.entities, media_type = EXCLUDED.media_type,
                file_id = EXCLUDED.file_id, file_unique_id = EXCLUDED.file_unique_id,
                media_group_id = EXCLUDED.media_group_id, special_payload = EXCLUDED.special_payload,
                is_topic_message = EXCLUDED.is_topic_message, created_at = EXCLUDED.created_at,
                edited_at = NULL, migrated_history = FALSE
            WHERE messages.migrated_history
            RETURNING 1
        ),
        ucc AS (
            INSERT INTO user_chat_counters (
                chat_id, user_id, msg_count, word_count, char_count, emoji_count, command_count,
                photo_count, video_count, voice_count, video_note_count, sticker_count, gif_count,
                doc_count, reply_count, forward_count, last_msg_at
            )
            SELECT
                $1, $16, 1, $17, $18, $19, $20,
                $21, $22, $23, $24, $25, $26,
                $27, $28, $29, $15
            WHERE EXISTS (SELECT 1 FROM ins) AND $16::BIGINT IS NOT NULL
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
        ),
        ws AS (
            INSERT INTO word_stats (chat_id, user_id, word, cnt, last_used_at)
            SELECT $1, $16, t.w, t.c, $15
            FROM UNNEST($30::text[], $31::bigint[]) AS t(w, c)
            WHERE EXISTS (SELECT 1 FROM ins) AND $16::BIGINT IS NOT NULL
            ORDER BY t.w
            ON CONFLICT (chat_id, user_id, word) DO UPDATE SET
                cnt = word_stats.cnt + EXCLUDED.cnt,
                last_used_at = GREATEST(word_stats.last_used_at, EXCLUDED.last_used_at)
        ),
        cws AS (
            INSERT INTO chat_word_stats (chat_id, word, cnt)
            SELECT $1, t.w, t.c
            FROM UNNEST($30::text[], $31::bigint[]) AS t(w, c)
            WHERE EXISTS (SELECT 1 FROM ins) AND $16::BIGINT IS NOT NULL
            ORDER BY t.w
            ON CONFLICT (chat_id, word) DO UPDATE SET
                cnt = chat_word_stats.cnt + EXCLUDED.cnt
        ),
        uws AS (
            INSERT INTO user_word_stats (user_id, word, cnt)
            SELECT $16, t.w, t.c
            FROM UNNEST($30::text[], $31::bigint[]) AS t(w, c)
            WHERE EXISTS (SELECT 1 FROM ins) AND $16::BIGINT IS NOT NULL
            ORDER BY t.w
            ON CONFLICT (user_id, word) DO UPDATE SET
                cnt = user_word_stats.cnt + EXCLUDED.cnt
        )
        SELECT EXISTS (SELECT 1 FROM ins)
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
    .bind(user_id_for_stats)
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
    .bind(&words)
    .bind(&counts)
    .bind(msg.media_group_id)
    .bind(&msg.special_payload)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(inserted)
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
        let words: Vec<&str> = tokens.keys().map(String::as_str).collect();
        let counts: Vec<i64> = tokens.values().copied().collect();

        sqlx::query(
            r#"
            WITH ws AS (
                INSERT INTO word_stats (chat_id, user_id, word, cnt, last_used_at)
                SELECT $1, $2, t.w, t.c, $5
                FROM UNNEST($3::text[], $4::bigint[]) AS t(w, c)
                ORDER BY t.w
                ON CONFLICT (chat_id, user_id, word) DO UPDATE SET
                    cnt = word_stats.cnt + EXCLUDED.cnt,
                    last_used_at = GREATEST(word_stats.last_used_at, EXCLUDED.last_used_at)
            ),
            cws AS (
                INSERT INTO chat_word_stats (chat_id, word, cnt)
                SELECT $1, t.w, t.c
                FROM UNNEST($3::text[], $4::bigint[]) AS t(w, c)
                ORDER BY t.w
                ON CONFLICT (chat_id, word) DO UPDATE SET
                    cnt = chat_word_stats.cnt + EXCLUDED.cnt
            ),
            uws AS (
                INSERT INTO user_word_stats (user_id, word, cnt)
                SELECT $2, t.w, t.c
                FROM UNNEST($3::text[], $4::bigint[]) AS t(w, c)
                ORDER BY t.w
                ON CONFLICT (user_id, word) DO UPDATE SET
                    cnt = user_word_stats.cnt + EXCLUDED.cnt
            )
            SELECT 1
            "#,
        )
        .bind(chat_id)
        .bind(user_id)
        .bind(&words)
        .bind(&counts)
        .bind(msg_time)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(())
}

#[derive(FromRow)]
struct ChatCombinedRow {
    title: String,
    msgs: i64,
    stickers: i64,
    gifs: i64,
    videos: i64,
    photos: i64,
    voices: i64,
    files: i64,
    first_seen: Option<DateTime<Utc>>,
}

pub async fn get_chat_activity_rank(pool: &PgPool, chat_id: i64) -> AppResult<i64> {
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
    Ok(rank)
}

pub async fn get_chat_stats(pool: &PgPool, chat_id: i64) -> AppResult<ChatStatSummary> {
    get_chat_stats_with_rank(pool, chat_id, None).await
}

pub async fn get_chat_stats_with_rank(
    pool: &PgPool,
    chat_id: i64,
    precomputed_rank: Option<i64>,
) -> AppResult<ChatStatSummary> {
    let combined_fut = sqlx::query_as::<_, ChatCombinedRow>(
        r#"
        SELECT
            COALESCE((SELECT title FROM chats WHERE chat_id = $1), 'Этот чат') AS title,
            COALESCE(SUM(msg_count), 0)::BIGINT AS msgs,
            COALESCE(SUM(sticker_count), 0)::BIGINT AS stickers,
            COALESCE(SUM(gif_count), 0)::BIGINT AS gifs,
            COALESCE(SUM(video_count + video_note_count), 0)::BIGINT AS videos,
            COALESCE(SUM(photo_count), 0)::BIGINT AS photos,
            COALESCE(SUM(voice_count), 0)::BIGINT AS voices,
            COALESCE(SUM(doc_count), 0)::BIGINT AS files,
            COALESCE(
                (SELECT created_at FROM messages WHERE chat_id = $1 ORDER BY created_at ASC LIMIT 1),
                (SELECT created_at FROM chats WHERE chat_id = $1)
            ) AS first_seen
        FROM user_chat_counters
        WHERE chat_id = $1
        "#,
    )
    .bind(chat_id)
    .fetch_one(pool);

    let (row, rank) = match precomputed_rank {
        Some(r) => (combined_fut.await?, r),
        None => {
            let (row_res, rank_res) =
                tokio::join!(combined_fut, get_chat_activity_rank(pool, chat_id));
            (row_res?, rank_res?)
        }
    };

    let tracking_days = row
        .first_seen
        .map(|ts| ((Utc::now() - ts).num_days()).max(1))
        .unwrap_or(1);

    Ok(ChatStatSummary {
        title: row.title,
        total_messages: row.msgs,
        stickers: row.stickers,
        gifs: row.gifs,
        videos: row.videos,
        photos: row.photos,
        voices: row.voices,
        files: row.files,
        activity_rank: rank,
        tracking_days,
    })
}

#[derive(FromRow)]
struct UserAndChatTotalsRow {
    user_msgs: i64,
    chat_msgs: i64,
    user_stickers: i64,
    chat_stickers: i64,
    user_gifs: i64,
    chat_gifs: i64,
    user_videos: i64,
    chat_videos: i64,
    user_photos: i64,
    chat_photos: i64,
    user_voices: i64,
    chat_voices: i64,
    user_files: i64,
    chat_files: i64,
    user_commands: i64,
    chat_commands: i64,
}

pub async fn get_user_chat_stats(
    pool: &PgPool,
    chat_id: i64,
    user_id: i64,
) -> AppResult<Option<UserChatStatSummary>> {
    let totals = sqlx::query_as::<_, UserAndChatTotalsRow>(
        r#"
        SELECT
            COALESCE(SUM(msg_count) FILTER (WHERE user_id = $2), 0)::BIGINT AS user_msgs,
            COALESCE(SUM(msg_count), 0)::BIGINT AS chat_msgs,
            COALESCE(SUM(sticker_count) FILTER (WHERE user_id = $2), 0)::BIGINT AS user_stickers,
            COALESCE(SUM(sticker_count), 0)::BIGINT AS chat_stickers,
            COALESCE(SUM(gif_count) FILTER (WHERE user_id = $2), 0)::BIGINT AS user_gifs,
            COALESCE(SUM(gif_count), 0)::BIGINT AS chat_gifs,
            COALESCE(SUM(video_count + video_note_count) FILTER (WHERE user_id = $2), 0)::BIGINT AS user_videos,
            COALESCE(SUM(video_count + video_note_count), 0)::BIGINT AS chat_videos,
            COALESCE(SUM(photo_count) FILTER (WHERE user_id = $2), 0)::BIGINT AS user_photos,
            COALESCE(SUM(photo_count), 0)::BIGINT AS chat_photos,
            COALESCE(SUM(voice_count) FILTER (WHERE user_id = $2), 0)::BIGINT AS user_voices,
            COALESCE(SUM(voice_count), 0)::BIGINT AS chat_voices,
            COALESCE(SUM(doc_count) FILTER (WHERE user_id = $2), 0)::BIGINT AS user_files,
            COALESCE(SUM(doc_count), 0)::BIGINT AS chat_files,
            COALESCE(SUM(command_count) FILTER (WHERE user_id = $2), 0)::BIGINT AS user_commands,
            COALESCE(SUM(command_count), 0)::BIGINT AS chat_commands
        FROM user_chat_counters
        WHERE chat_id = $1
        "#,
    )
    .bind(chat_id)
    .bind(user_id)
    .fetch_one(pool)
    .await?;

    if totals.user_msgs == 0 {
        return Ok(None);
    }

    let lexicon_fut = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*)::BIGINT FROM word_stats WHERE chat_id = $1 AND user_id = $2",
    )
    .bind(chat_id)
    .bind(user_id)
    .fetch_one(pool);

    let top_words_fut = sqlx::query_as::<_, WordCount>(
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
    .fetch_all(pool);

    let (lexicon_size, top_words) = tokio::try_join!(lexicon_fut, top_words_fut)?;

    Ok(Some(UserChatStatSummary {
        user_messages: totals.user_msgs,
        chat_messages: totals.chat_msgs,
        stickers: totals.user_stickers,
        chat_stickers: totals.chat_stickers,
        photos: totals.user_photos,
        chat_photos: totals.chat_photos,
        gifs: totals.user_gifs,
        chat_gifs: totals.chat_gifs,
        videos: totals.user_videos,
        chat_videos: totals.chat_videos,
        voices: totals.user_voices,
        chat_voices: totals.chat_voices,
        files: totals.user_files,
        chat_files: totals.chat_files,
        commands: totals.user_commands,
        chat_commands: totals.chat_commands,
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
    let totals_fut = sqlx::query_as::<_, GlobalTotalsRow>(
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
    .fetch_one(pool);

    let lexicon_fut = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*)::BIGINT FROM user_word_stats WHERE user_id = $1",
    )
    .bind(user_id)
    .fetch_one(pool);

    let top_words_fut = get_user_top_words(pool, user_id, 5);

    let (totals_res, lexicon_res, top_words_res) =
        tokio::join!(totals_fut, lexicon_fut, top_words_fut);

    let totals = totals_res?;
    let lexicon_size = lexicon_res?;
    let top_words = top_words_res?;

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
