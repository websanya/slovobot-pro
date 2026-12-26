use std::borrow::Cow;
use std::collections::BTreeMap;

use unicode_segmentation::UnicodeSegmentation;

/// Strictly sorted stop-word list for O(log N) `binary_search`.
const RU_STOP_WORDS: &[&str] = &[
    "com",
    "http",
    "https",
    "net",
    "org",
    "www",
    "более",
    "будем",
    "будет",
    "буду",
    "будут",
    "была",
    "были",
    "было",
    "быть",
    "вдруг",
    "весь",
    "вообще",
    "вроде",
    "всегда",
    "всего",
    "всем",
    "всех",
    "даже",
    "здесь",
    "какая",
    "какие",
    "какое",
    "какой",
    "когда",
    "конечно",
    "которая",
    "которое",
    "которые",
    "который",
    "между",
    "менее",
    "него",
    "нее",
    "нему",
    "никогда",
    "ними",
    "около",
    "очень",
    "перед",
    "после",
    "потом",
    "потому",
    "почти",
    "просто",
    "своей",
    "свои",
    "своих",
    "свой",
    "себе",
    "себя",
    "такая",
    "такие",
    "такое",
    "такой",
    "тебе",
    "тебя",
    "теперь",
    "тогда",
    "только",
    "через",
    "чтоб",
    "чтобы",
    "этим",
    "этих",
    "этого",
    "этой",
    "этом",
    "этому",
    "этот",
    "эту",
];

/// Одна графема является эмодзи. Чистый ASCII отклоняется, кроме keycap.
pub fn is_emoji_grapheme(g: &str) -> bool {
    let mut chars = g.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    // ASCII-основа допустима только в keycap: [0-9#*] + U+FE0F? + U+20E3.
    if first.is_ascii() {
        return matches!(first, '0'..='9' | '#' | '*')
            && matches!(chars.as_str(), "\u{20E3}" | "\u{FE0F}\u{20E3}");
    }
    match u32::from(first) {
        // Одиночный модификатор тона кожи.
        0x1F3FB..=0x1F3FF => false,
        // Флаг: только пара региональных индикаторов.
        0x1F1E6..=0x1F1FF => chars
            .next()
            .is_some_and(|c| matches!(u32::from(c), 0x1F1E6..=0x1F1FF)),
        code => matches!(
            code,
            0x203C
                | 0x2049
                | 0x2122
                | 0x2139
                | 0x2194..=0x21AA
                | 0x2300..=0x23FF
                | 0x24C2
                | 0x25AA..=0x25AB
                | 0x25B6
                | 0x25C0
                | 0x25FB..=0x25FE
                | 0x2600..=0x27BF
                | 0x2934..=0x2935
                | 0x2B05..=0x2B07
                | 0x2B1B..=0x2B1C
                | 0x2B50
                | 0x2B55
                | 0x3030
                | 0x303D
                | 0x3297
                | 0x3299
                | 0x1F000..=0x1F1E5
                | 0x1F200..=0x1F3FA
                | 0x1F400..=0x1FAFF
        ),
    }
}

/// Строка состоит ровно из одной эмодзи-графемы.
pub fn is_single_emoji_grapheme(s: &str) -> bool {
    // Одна графема может быть сколь угодно длинной, поэтому лимит сохранен.
    if s.chars().count() > 12 {
        return false;
    }
    let mut graphemes = s.graphemes(true);
    matches!(
        (graphemes.next(), graphemes.next()),
        (Some(g), None) if is_emoji_grapheme(g)
    )
}

fn is_skipped_token(raw_part: &str) -> bool {
    let trimmed = raw_part.trim_matches(|c: char| {
        matches!(
            c,
            '(' | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '<'
                | '>'
                | '"'
                | '\''
                | '«'
                | '»'
                | ','
                | ';'
                | ':'
                | '!'
                | '?'
        )
    });
    if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.starts_with('@') {
        return true;
    }
    let lower = trimmed.as_bytes();
    let starts_ci = |prefix: &[u8]| {
        lower
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    starts_ci(b"http://") || starts_ci(b"https://") || starts_ci(b"www.") || starts_ci(b"t.me/")
}

/// Tokenize text into normalized word counts (sorted BTreeMap for deadlock-free Postgres upserts).
pub fn tokenize_words(text: &str, min_word_len: usize) -> (BTreeMap<String, i64>, i64) {
    let mut counts: BTreeMap<String, i64> = BTreeMap::new();
    let mut total_words = 0i64;
    let mut normalized = String::with_capacity(48);

    for raw_part in text.split_whitespace() {
        if raw_part.is_empty() || is_skipped_token(raw_part) {
            continue;
        }

        // Split on non-alphabetic characters while preserving internal hyphens
        for piece in raw_part.split(|c: char| !c.is_alphabetic() && c != '-') {
            let clean = piece.trim_matches('-');
            if clean.is_empty() {
                continue;
            }
            normalized.clear();
            let mut char_len = 0usize;
            for c in clean.chars() {
                match c {
                    'Ё' | 'ё' => {
                        normalized.push('е');
                        char_len += 1;
                    }
                    other => {
                        for lc in other.to_lowercase() {
                            normalized.push(lc);
                            char_len += 1;
                        }
                    }
                }
            }

            if char_len == 0 {
                continue;
            }
            total_words += 1;

            if char_len < min_word_len || char_len > 48 {
                continue;
            }
            if RU_STOP_WORDS.binary_search(&normalized.as_str()).is_ok() {
                continue;
            }
            if let Some(cnt) = counts.get_mut(normalized.as_str()) {
                *cnt += 1;
            } else {
                counts.insert(normalized.clone(), 1);
            }
        }
    }

    (counts, total_words)
}

/// Extract normalized word frequencies, total words, character count, emoji count, and slash-command flag.
pub fn extract_text_stats(
    text: Option<&str>,
    min_word_len: usize,
) -> (BTreeMap<String, i64>, i64, i64, i64, bool) {
    match text {
        Some(t) => {
            let is_cmd = t.trim_start().starts_with('/');
            let (toks, wc) = if is_cmd {
                (BTreeMap::new(), 0)
            } else {
                tokenize_words(t, min_word_len)
            };
            (toks, wc, t.chars().count() as i64, count_emojis(t), is_cmd)
        }
        None => (BTreeMap::new(), 0, 0, 0, false),
    }
}

/// Count Unicode emoji graphemes in a message.
pub fn count_emojis(text: &str) -> i64 {
    // Fast byte scan: ASCII (<= 0x7F) and Cyrillic (0xD0..=0xD1) never contain emoji codepoints (>= U+2000, lead byte >= 0xE2).
    if !text.bytes().any(|b| b >= 0xE2) {
        return 0;
    }
    text.graphemes(true)
        .filter(|g| is_emoji_grapheme(g))
        .count() as i64
}

pub fn plural_ru<'a>(n: i64, one: &'a str, few: &'a str, many: &'a str) -> &'a str {
    let abs = n.unsigned_abs();
    let mod100 = abs % 100;
    let mod10 = abs % 10;
    if (11..=14).contains(&mod100) {
        many
    } else if mod10 == 1 {
        one
    } else if (2..=4).contains(&mod10) {
        few
    } else {
        many
    }
}

pub fn format_ru_duration(secs: i64) -> String {
    let secs = secs.max(0);
    if secs < 60 {
        return "несколько секунд".to_owned();
    }
    let mins = secs / 60;
    if mins < 60 {
        return format!("{} {}", mins, plural_ru(mins, "минута", "минуты", "минут"));
    }
    let hours = mins / 60;
    if hours < 24 {
        return format!("{} {}", hours, plural_ru(hours, "час", "часа", "часов"));
    }
    let days = hours / 24;
    if days < 30 {
        return format!("{} {}", days, plural_ru(days, "день", "дня", "дней"));
    }
    let months = days / 30;
    if months == 1 {
        return "месяц".to_owned();
    }
    if months < 12 {
        return format!(
            "{} {}",
            months,
            plural_ru(months, "месяц", "месяца", "месяцев")
        );
    }
    let years = months / 12;
    format!("{} {}", years, plural_ru(years, "год", "года", "лет"))
}

/// Formats a duration in nominative Russian with exact seconds/minutes (e.g. `15 секунд`,
/// `1 минута 15 секунд`, `1 час 30 минут`). Used for cooldown settings displays.
pub fn format_ru_duration_exact(secs: i64) -> String {
    let secs = secs.max(0);
    if secs < 60 {
        return format!("{secs} {}", plural_ru(secs, "секунда", "секунды", "секунд"));
    }
    let mins = secs / 60;
    let rem_secs = secs % 60;
    if mins < 60 {
        let min_part = format!("{mins} {}", plural_ru(mins, "минута", "минуты", "минут"));
        if rem_secs == 0 {
            return min_part;
        }
        return format!(
            "{min_part} {rem_secs} {}",
            plural_ru(rem_secs, "секунда", "секунды", "секунд")
        );
    }
    let hours = mins / 60;
    let rem_mins = mins % 60;
    if hours < 24 {
        let hour_part = format!("{hours} {}", plural_ru(hours, "час", "часа", "часов"));
        if rem_mins == 0 && rem_secs == 0 {
            return hour_part;
        }
        if rem_secs == 0 {
            return format!(
                "{hour_part} {rem_mins} {}",
                plural_ru(rem_mins, "минута", "минуты", "минут")
            );
        }
        if rem_mins == 0 {
            return format!(
                "{hour_part} {rem_secs} {}",
                plural_ru(rem_secs, "секунда", "секунды", "секунд")
            );
        }
        return format!(
            "{hour_part} {rem_mins} {} {rem_secs} {}",
            plural_ru(rem_mins, "минута", "минуты", "минут"),
            plural_ru(rem_secs, "секунда", "секунды", "секунд")
        );
    }
    let days = hours / 24;
    let rem_hours = hours % 24;
    let day_part = format!("{days} {}", plural_ru(days, "день", "дня", "дней"));
    if rem_hours == 0 {
        day_part
    } else {
        format!(
            "{day_part} {rem_hours} {}",
            plural_ru(rem_hours, "час", "часа", "часов")
        )
    }
}

pub fn format_ru_duration_accusative(secs: i64) -> String {
    let secs = secs.max(0);
    if secs < 60 {
        let s = secs.max(1);
        return format!("{s} {}", plural_ru(s, "секунду", "секунды", "секунд"));
    }
    let mins = secs / 60;
    let rem_secs = secs % 60;
    if mins < 60 {
        let min_part = format!("{mins} {}", plural_ru(mins, "минуту", "минуты", "минут"));
        if rem_secs == 0 {
            return min_part;
        }
        return format!(
            "{min_part} {rem_secs} {}",
            plural_ru(rem_secs, "секунду", "секунды", "секунд")
        );
    }
    let hours = mins / 60;
    let rem_mins = mins % 60;
    if hours < 24 {
        let hour_part = format!("{hours} {}", plural_ru(hours, "час", "часа", "часов"));
        if rem_mins == 0 {
            return hour_part;
        }
        return format!(
            "{hour_part} {rem_mins} {}",
            plural_ru(rem_mins, "минуту", "минуты", "минут")
        );
    }
    let days = hours / 24;
    format!("{days} {}", plural_ru(days, "день", "дня", "дней"))
}

pub fn format_number(n: i64) -> String {
    let neg = n < 0;
    let digits = n.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    for (i, ch) in digits.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(' ');
        }
        out.push(ch);
    }
    if neg {
        out.push('-');
    }
    out.chars().rev().collect()
}

pub fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

pub fn escape_html(s: &str) -> Cow<'_, str> {
    if !s.bytes().any(|b| matches!(b, b'&' | b'<' | b'>' | b'"')) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_words_are_strictly_sorted() {
        assert!(
            RU_STOP_WORDS.windows(2).all(|w| w[0] < w[1]),
            "RU_STOP_WORDS must stay sorted for binary_search"
        );
    }

    #[test]
    fn tokenizes_russian_and_skips_urls_commands() {
        let (map, total) = tokenize_words(
            "/stat Привет, привет! (https://example.com) (@user) www.site.ru Ёлка ёлка — супер-код",
            4,
        );
        assert_eq!(map.get("привет"), Some(&2));
        assert_eq!(map.get("елка"), Some(&2));
        assert_eq!(map.get("супер-код"), Some(&1));
        assert!(!map.contains_key("stat"));
        assert!(!map.contains_key("user"));
        assert!(!map.contains_key("example"));
        assert!(!map.contains_key("site"));
        assert!(total >= 5);
    }

    #[test]
    fn counts_emojis_accurately() {
        assert_eq!(count_emojis("Привет 😊🔥👍🏽 мир!"), 3);
        assert_eq!(count_emojis("Просто текст 123"), 0);
    }

    #[test]
    fn formats_russian_durations() {
        assert_eq!(format_ru_duration(12), "несколько секунд");
        assert_eq!(format_ru_duration(300), "5 минут");
        assert_eq!(format_ru_duration(4 * 86_400), "4 дня");
        assert_eq!(format_ru_duration(35 * 86_400), "месяц");
        assert_eq!(format_ru_duration_accusative(15), "15 секунд");
        assert_eq!(format_ru_duration_accusative(75), "1 минуту 15 секунд");
        assert_eq!(format_ru_duration_accusative(120), "2 минуты");
        assert_eq!(format_ru_duration_accusative(150), "2 минуты 30 секунд");
        assert_eq!(format_ru_duration_accusative(5400), "1 час 30 минут");
        assert_eq!(format_ru_duration_exact(15), "15 секунд");
        assert_eq!(format_ru_duration_exact(75), "1 минута 15 секунд");
        assert_eq!(format_ru_duration_exact(5400), "1 час 30 минут");
        assert_eq!(format_ru_duration_exact(86_400), "1 день");
    }

    #[test]
    fn formats_numbers_with_russian_spaces() {
        assert_eq!(format_number(0), "0");
        assert_eq!(format_number(999), "999");
        assert_eq!(format_number(1_234), "1 234");
        assert_eq!(format_number(1_234_567), "1 234 567");
        assert_eq!(format_number(-42_000), "-42 000");
    }
}
