use crate::db::archive::ArchivedMessage;
use crate::db::stats::{ChatStatSummary, UserChatStatSummary, UserGlobalStatSummary, WordCount};
use crate::features::text::{capitalize_first, escape_html, format_number, plural_ru};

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
         Вы написали {} {}\n\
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
        plural_ru(stat.user_messages, "сообщение", "сообщения", "сообщений"),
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
        top_block.push_str("Топ-100 самых используемых вами слов — /top\n");
    }

    format!(
        "{}, на данный момент:\n\
         Вы отправили {} {}. ✉️\n\
         Суммарное количество слов: {}.\n\
         В том числе {} Emoji. 😉\n\
         В среднем слов в каждом сообщении: {}.\n\
         Запас вашего лексикона насчитывает {} {}. 📙\n\
         Общих чатов: {}.\n\
         {}\n\
         #МояСтатистикаСловоБот",
        escape_html(mention),
        format_number(stat.total_messages),
        plural_ru(stat.total_messages, "сообщение", "сообщения", "сообщений"),
        format_number(stat.total_words),
        format_number(stat.total_emojis),
        avg_words,
        format_number(stat.lexicon_size),
        plural_ru(stat.lexicon_size, "слово", "слова", "слов"),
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

/// Telegram Forum guard: messages posted in a topic without replying to anyone still carry
/// `reply_to_message_id == message_thread_id`. Treat those as root messages.
pub fn effective_reply_parent(msg: &ArchivedMessage) -> Option<i32> {
    let reply_id = msg.reply_to_message_id?;
    if msg.is_topic_message && Some(reply_id) == msg.message_thread_id {
        return None;
    }
    Some(reply_id)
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
