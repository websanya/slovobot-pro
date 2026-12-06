use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;

use crate::db::archive::{self, ArchivedMessage};
use crate::db::stats::{ChatStatSummary, UserChatStatSummary, UserGlobalStatSummary, WordCount};
use crate::error::AppResult;
use crate::features::text::{
    capitalize_first, escape_html, format_number, format_ru_duration, plural_ru,
};

pub fn format_chat_stat(stat: &ChatStatSummary) -> String {
    let days_word = plural_ru(stat.tracking_days, "день", "дня", "дней");
    format!(
        "<b>{}</b>\n\n\
         💬 Сообщений: {}\n\
         ✳️ Стикеров: {}\n\
         🌟 GIF: {}\n\
         🎥 Видео: {}\n\
         📸 Изображений: {}\n\
         🎙 Голосовых: {}\n\
         📎 Файлов: {}\n\n\
         Чат занимает {} место в рейтинге активности.\n\n\
         Статистика за {} {}.\n\n\
         #статистикаЧатаСловоБот",
        escape_html(&stat.title),
        format_number(stat.total_messages),
        format_number(stat.stickers),
        format_number(stat.gifs),
        format_number(stat.videos),
        format_number(stat.photos),
        format_number(stat.voices),
        format_number(stat.files),
        stat.activity_rank,
        stat.tracking_days,
        days_word,
    )
}

pub fn format_user_chat_me(
    display_name: &str,
    stat: &UserChatStatSummary,
    bot_username: &str,
) -> String {
    let msg_pct = pct(stat.user_messages, stat.chat_messages);
    let fav_media = favorite_media_label(stat);

    let mut words_block = String::new();
    if !stat.top_words.is_empty() {
        words_block.push_str("\nЧаще всего вы используете следующие слова:\n");
        for (idx, w) in stat.top_words.iter().enumerate() {
            let prefix = medal_prefix(idx + 1);
            words_block.push_str(&format!(
                "{prefix}{}. {} ({})\n",
                idx + 1,
                escape_html(&capitalize_first(&w.word)),
                format_number(w.cnt)
            ));
        }
    }

    format!(
        "<b>{}</b>\n\n\
         Вы написали {} сообщений\n\
         ({}% от общего количества сообщений чата).\n\n\
         Самый используемый тип медиа:\n\
         {}\n\
         {}\n\
         Ваш лексикон в этом чате насчитывает {} {}.\n\n\
         Ваш вклад в чат:\n\
         Стикеры: {} ({}%)\n\
         Изображения: {} ({}%)\n\
         GIF: {} ({}%)\n\
         Видео: {} ({}%)\n\
         Голосовые сообщения: {} ({}%)\n\
         Файлы: {} ({}%)\n\
         Команды ботов: {} ({}%)\n\n\
         <a href=\"https://t.me/{}?start=me\">Полная персональная статистика</a>\n\
         #статистикаСловоБот",
        escape_html(display_name),
        format_number(stat.user_messages),
        msg_pct,
        fav_media,
        words_block,
        format_number(stat.lexicon_size),
        plural_ru(stat.lexicon_size, "слово", "слова", "слов"),
        format_number(stat.stickers),
        pct(stat.stickers, stat.chat_stickers),
        format_number(stat.photos),
        pct(stat.photos, stat.chat_photos),
        format_number(stat.gifs),
        pct(stat.gifs, stat.chat_gifs),
        format_number(stat.videos),
        pct(stat.videos, stat.chat_videos),
        format_number(stat.voices),
        pct(stat.voices, stat.chat_voices),
        format_number(stat.files),
        pct(stat.files, stat.chat_files),
        format_number(stat.commands),
        pct(stat.commands, stat.chat_commands),
        escape_html(bot_username),
    )
}

pub fn format_user_dm_me(mention: &str, stat: &UserGlobalStatSummary) -> String {
    let avg_words = if stat.total_messages > 0 {
        stat.total_words / stat.total_messages
    } else {
        0
    };

    let mut top_block = String::new();
    if !stat.top_words.is_empty() {
        top_block.push_str("\nЧаще всего вы используете следующие слова:\n");
        for (idx, w) in stat.top_words.iter().enumerate() {
            let prefix = medal_prefix(idx + 1);
            top_block.push_str(&format!(
                "{prefix}{}. {} ({})\n",
                idx + 1,
                escape_html(&capitalize_first(&w.word)),
                format_number(w.cnt)
            ));
        }
        top_block.push_str("Топ 100 самых используемых вами слов — /top\n");
    }

    format!(
        "{}, на данный момент:\n\
         Вы отправили {} сообщений. ✉️\n\
         Суммарное количество слов в которых: {}.\n\
         В том числе {} Emoji. 😉\n\
         В среднем слов в каждом сообщении: {}.\n\
         Запас вашего лексикона насчитывает {} слов. 📙\n\
         Общих чатов: {}.\n\
         {}\n\
         #МояСтатистикаСловоБот",
        escape_html(mention),
        format_number(stat.total_messages),
        format_number(stat.total_words),
        format_number(stat.total_emojis),
        avg_words,
        format_number(stat.lexicon_size),
        stat.common_chats,
        top_block,
    )
}

pub fn format_top_words(title: &str, words: &[WordCount]) -> String {
    if words.is_empty() {
        return "Пока недостаточно данных для топа слов.".to_owned();
    }
    let mut out = format!("<b>{}</b>\n\n", escape_html(title));
    for (idx, w) in words.iter().enumerate() {
        let prefix = medal_prefix(idx + 1);
        out.push_str(&format!(
            "{prefix}{}. {} ({})\n",
            idx + 1,
            escape_html(&capitalize_first(&w.word)),
            format_number(w.cnt)
        ));
    }
    out
}

#[derive(Debug, Clone)]
pub struct HotThread {
    pub root_message_id: i32,
    pub thread_id: Option<i32>,
    pub snippet: String,
    pub reply_count: usize,
    pub unique_authors: usize,
    pub created_at: DateTime<Utc>,
    pub latest_at: DateTime<Utc>,
}

/// Resolve top 10 most-discussed reply threads over the last 24 hours.
/// Correctly ignores Telegram Forum's implicit `reply_to_message_id == message_thread_id` pointer.
pub async fn compute_hot_threads_24h(
    pool: &PgPool,
    chat_id: i64,
    now: DateTime<Utc>,
    limit: usize,
) -> AppResult<Vec<HotThread>> {
    let since = now - Duration::hours(24);
    let recent = archive::get_recent_messages(pool, chat_id, since, 10_000).await?;
    if recent.is_empty() {
        return Ok(Vec::new());
    }

    let mut by_id: HashMap<i32, ArchivedMessage> =
        recent.iter().cloned().map(|m| (m.message_id, m)).collect();

    // Fetch missing parent ancestors referenced by recent replies (up to 3 hops)
    for _ in 0..3 {
        let missing: Vec<i32> = by_id
            .values()
            .filter_map(effective_reply_parent)
            .filter(|pid| !by_id.contains_key(pid))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        if missing.is_empty() {
            break;
        }
        let fetched = archive::get_messages_by_ids(pool, chat_id, &missing).await?;
        if fetched.is_empty() {
            break;
        }
        for m in fetched {
            by_id.insert(m.message_id, m);
        }
    }

    struct Agg {
        reply_count: usize,
        authors: HashSet<i64>,
        latest_at: DateTime<Utc>,
    }

    let mut threads: HashMap<i32, Agg> = HashMap::new();

    for msg in &recent {
        let Some(first_parent) = effective_reply_parent(msg) else {
            continue;
        };
        // Walk up reply chain with cycle protection
        let mut curr = first_parent;
        let mut visited = HashSet::new();
        visited.insert(msg.message_id);
        for _ in 0..50 {
            if !visited.insert(curr) {
                break;
            }
            if let Some(parent_msg) = by_id.get(&curr)
                && let Some(next_parent) = effective_reply_parent(parent_msg)
            {
                curr = next_parent;
                continue;
            }
            break;
        }

        let entry = threads.entry(curr).or_insert_with(|| Agg {
            reply_count: 0,
            authors: HashSet::new(),
            latest_at: msg.created_at,
        });
        entry.reply_count += 1;
        if let Some(uid) = msg.user_id {
            entry.authors.insert(uid);
        }
        if msg.created_at > entry.latest_at {
            entry.latest_at = msg.created_at;
        }
    }

    let mut result: Vec<HotThread> = threads
        .into_iter()
        .map(|(root_id, agg)| {
            let root = by_id.get(&root_id);
            let snippet = root
                .and_then(|m| m.text.as_deref())
                .map(truncate_snippet)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Сообщение".to_owned());
            let created_at = root.map(|m| m.created_at).unwrap_or(agg.latest_at);
            let thread_id = root.and_then(|m| m.message_thread_id);
            HotThread {
                root_message_id: root_id,
                thread_id,
                snippet,
                reply_count: agg.reply_count,
                unique_authors: agg.authors.len(),
                created_at,
                latest_at: agg.latest_at,
            }
        })
        .collect();

    result.sort_by(|a, b| {
        b.reply_count
            .cmp(&a.reply_count)
            .then_with(|| b.unique_authors.cmp(&a.unique_authors))
            .then_with(|| b.latest_at.cmp(&a.latest_at))
    });
    result.truncate(limit);
    Ok(result)
}

pub fn format_hot_threads(chat_id: i64, threads: &[HotThread], now: DateTime<Utc>) -> String {
    if threads.is_empty() {
        return "🔥 За последние 24 часа активных тредов не найдено.".to_owned();
    }
    let stripped_id = strip_supergroup_prefix(chat_id);
    let mut out = String::from("🔥 <b>Треды за последние 24 часа</b>\n\n");
    for (idx, t) in threads.iter().enumerate() {
        let age_secs = (now - t.created_at).num_seconds().max(0);
        let age_str = format_ru_duration(age_secs);
        let replies_word = plural_ru(t.reply_count as i64, "ответ", "ответа", "ответов");
        if let Some(cid) = stripped_id {
            let link = match t.thread_id {
                Some(tid) if tid > 1 => {
                    format!("https://t.me/c/{cid}/{}?thread={tid}", t.root_message_id)
                }
                _ => format!("https://t.me/c/{cid}/{}", t.root_message_id),
            };
            out.push_str(&format!(
                "{}. <a href=\"{}\">{}</a> — {} {} ({} назад)\n",
                idx + 1,
                link,
                escape_html(&t.snippet),
                t.reply_count,
                replies_word,
                age_str,
            ));
        } else {
            out.push_str(&format!(
                "{}. {} — {} {} ({} назад)\n",
                idx + 1,
                escape_html(&t.snippet),
                t.reply_count,
                replies_word,
                age_str,
            ));
        }
    }
    out.push_str("\n#треды_дня_от_СловоБота");
    out
}

/// Telegram Forum guard: messages posted in a topic without replying to anyone still carry
/// `reply_to_message_id == message_thread_id`. Treat those as root messages.
pub fn effective_reply_parent(msg: &ArchivedMessage) -> Option<i32> {
    let reply_id = msg.reply_to_message_id?;
    if msg.is_topic_message && Some(reply_id) == msg.message_thread_id {
        return None;
    }
    Some(reply_id)
}

fn strip_supergroup_prefix(chat_id: i64) -> Option<i64> {
    let s = chat_id.to_string();
    s.strip_prefix("-100")
        .and_then(|rest| rest.parse::<i64>().ok())
}

fn truncate_snippet(text: &str) -> String {
    let single_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = single_line.chars().collect();
    if chars.len() <= 42 {
        single_line
    } else {
        let mut s: String = chars[..40].iter().collect();
        s.push_str("...");
        s
    }
}

fn pct(part: i64, total: i64) -> i64 {
    if total <= 0 {
        0
    } else {
        ((part as f64 / total as f64) * 100.0).round() as i64
    }
}

fn medal_prefix(rank: usize) -> &'static str {
    match rank {
        1 => "🥇 ",
        2 => "🥈 ",
        3 => "🥉 ",
        _ => "",
    }
}

fn favorite_media_label(stat: &UserChatStatSummary) -> &'static str {
    let options = [
        (stat.photos, "Изображения 📸"),
        (stat.stickers, "Стикеры ✳️"),
        (stat.gifs, "GIF 🌟"),
        (stat.videos, "Видео 🎥"),
        (stat.voices, "Голосовые сообщения 🎙"),
        (stat.files, "Файлы 📎"),
    ];
    options
        .into_iter()
        .max_by_key(|(cnt, _)| *cnt)
        .filter(|(cnt, _)| *cnt > 0)
        .map(|(_, label)| label)
        .unwrap_or("Текст 💬")
}
