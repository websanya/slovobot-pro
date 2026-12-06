use std::collections::BTreeMap;

use unicode_segmentation::UnicodeSegmentation;

const RU_STOP_WORDS: &[&str] = &[
    "этот",
    "этой",
    "этом",
    "этих",
    "этим",
    "этого",
    "этому",
    "быть",
    "было",
    "была",
    "были",
    "будет",
    "будут",
    "буду",
    "будем",
    "только",
    "чтобы",
    "чтоб",
    "когда",
    "тогда",
    "очень",
    "даже",
    "теперь",
    "потом",
    "потому",
    "здесь",
    "тебя",
    "тебе",
    "себя",
    "себе",
    "свой",
    "свои",
    "своей",
    "своих",
    "него",
    "нее",
    "нему",
    "ними",
    "весь",
    "всех",
    "всем",
    "всего",
    "эту",
    "такой",
    "такая",
    "такие",
    "такое",
    "котор",
    "который",
    "которая",
    "которые",
    "которое",
    "после",
    "перед",
    "через",
    "между",
    "более",
    "менее",
    "около",
    "вдруг",
    "почти",
    "всегда",
    "никогда",
    "просто",
    "вообще",
    "конечно",
    "вроде",
    "какой",
    "какая",
    "какие",
    "какое",
    "https",
    "http",
    "www",
    "com",
    "org",
    "net",
];

/// Tokenize text into normalized word counts (sorted BTreeMap for deadlock-free Postgres upserts).
pub fn tokenize_words(text: &str, min_word_len: usize) -> (BTreeMap<String, i64>, i64) {
    let mut counts: BTreeMap<String, i64> = BTreeMap::new();
    let mut total_words = 0i64;

    for raw_part in text.split_whitespace() {
        let trimmed = raw_part.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('/')
            || trimmed.starts_with('@')
            || trimmed.starts_with("http://")
            || trimmed.starts_with("https://")
            || trimmed.starts_with("t.me/")
        {
            continue;
        }

        // Split on non-alphabetic characters while preserving internal hyphens
        for piece in trimmed.split(|c: char| !c.is_alphabetic() && c != '-') {
            let clean = piece.trim_matches('-');
            if clean.is_empty() {
                continue;
            }
            let normalized: String = clean
                .chars()
                .map(|c| match c {
                    'Ё' | 'ё' => 'е',
                    other => other.to_lowercase().next().unwrap_or(other),
                })
                .collect();

            let char_len = normalized.chars().count();
            if char_len == 0 {
                continue;
            }
            total_words += 1;

            if char_len < min_word_len || char_len > 48 {
                continue;
            }
            if RU_STOP_WORDS.contains(&normalized.as_str()) {
                continue;
            }
            *counts.entry(normalized).or_insert(0) += 1;
        }
    }

    (counts, total_words)
}

/// Count Unicode emoji graphemes in a message.
pub fn count_emojis(text: &str) -> i64 {
    text.graphemes(true)
        .filter(|g| is_emoji_grapheme(g))
        .count() as i64
}

pub fn is_emoji_grapheme(g: &str) -> bool {
    // Reject ASCII digits, letters, basic punctuation
    if g.is_ascii() {
        return false;
    }
    let mut has_emoji_base = false;
    for ch in g.chars() {
        let cp = ch as u32;
        if matches!(
            cp,
            0x1F300..=0x1FAFF
                | 0x2600..=0x27BF
                | 0x231A..=0x23FF
                | 0x2B05..=0x2B55
                | 0x3030
                | 0x303D
                | 0x3297
                | 0x3299
                | 0x1F1E6..=0x1F1FF
        ) {
            has_emoji_base = true;
            break;
        }
        if cp == 0x200D || cp == 0xFE0F {
            // ZWJ or emoji presentation selector alongside keycap/symbol
            continue;
        }
    }
    has_emoji_base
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

pub fn format_ru_duration_accusative(secs: i64) -> String {
    let secs = secs.max(0);
    if secs < 60 {
        return format!(
            "{} {}",
            secs.max(1),
            plural_ru(secs.max(1), "секунду", "секунды", "секунд")
        );
    }
    let mins = secs / 60;
    if mins < 60 {
        return format!("{} {}", mins, plural_ru(mins, "минуту", "минуты", "минут"));
    }
    let hours = mins / 60;
    if hours < 24 {
        return format!("{} {}", hours, plural_ru(hours, "час", "часа", "часов"));
    }
    let days = hours / 24;
    format!("{} {}", days, plural_ru(days, "день", "дня", "дней"))
}

pub fn format_number(n: i64) -> String {
    let neg = n < 0;
    let digits = n.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    for (i, ch) in digits.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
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

pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_russian_and_skips_urls_commands() {
        let (map, total) = tokenize_words(
            "/stat Привет, привет! https://example.com @user Ёлка ёлка — супер-код",
            4,
        );
        assert_eq!(map.get("привет"), Some(&2));
        assert_eq!(map.get("елка"), Some(&2));
        assert_eq!(map.get("супер-код"), Some(&1));
        assert!(!map.contains_key("stat"));
        assert!(!map.contains_key("user"));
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
    }
}
