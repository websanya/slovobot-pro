use std::sync::LazyLock;

use regex::RegexSet;

/// Safe Russian stems that contain substrings resembling profanity roots.
/// Checked BEFORE matching profanity roots to eliminate false positives.
const SAFE_STEMS: &[&str] = &[
    "оскорбл",
    "употребл",
    "углубл",
    "влюбл",
    "расслабл",
    "истребл",
    "колебл",
    "корабл",
    "стебл",
    "сабл",
    "ансамбл",
    "скипидар",
    "страхов",
    "подстрах",
    "перестрах",
    "застрах",
    "команд",
    "мандат",
    "хлеб",
    "ребен",
    "гребл",
    "оглобл",
    "дубл",
    "рубл",
    "табл",
    "публик",
    "штрих",
    "псих",
    "тихуш",
    "сухум",
    "небес",
    "лебед",
    "мебел",
    "щебен",
    "требу",
    "потреб",
    "учеб",
    "лечеб",
    "судеб",
    "свадеб",
    "хребет",
    "дебат",
    "кэшбек",
    "кешбек",
    "ребут",
    "дебют",
    "дебил", // crude, not mat
    "вебинар",
    "вебсан",
    "веб",
    "себе",
    "тебе",
    "небо",
    "греб",
    "погреб",
    "загреб",
    "скреб",
    "стеб",
    "колебан",
    "облак",
    "облик",
    "облож",
    "област",
    "облегч",
    "заблуд",
    "соблазн",
    "наблюд",
    "облигац",
    "облуч",
    "шаблон",
    "таблиц",
    "дублик",
    "рублев",
    "журавле",
    "бляшк",
    "блямб",
    "бляха",
    "мудр",
    "измудр",
    "премудр",
    "полудр",
    "пиджак",
    "эпизод",
    "эпидерм",
    "спидран",
    "худож",
    "худен",
    "худет",
    "худор",
    "худыш",
    "хутор",
    "хурм",
    "хунт",
    "хулиган",
    "пахуч",
    "духов",
    "шелух",
    "чепух",
    "чухн",
    "лохудр",
];

static MAT_REGEX_SET: LazyLock<RegexSet> = LazyLock::new(|| {
    RegexSet::new([
        // хуй / хуя / хуе / хуи / нахуй / похуй / охуеть / ахуеть / хули
        r"^(?:на|по|о|а|об|от|до|за|при|про|пере|под|вы|вз|раз|рас|с|у|ни|не|сука)?ху[йяеию][а-я]*$",
        r"^хул[ие][а-я]*$",
        // пизд*
        r"^(?:о|а|об|от|до|за|на|по|при|про|пере|под|вы|вз|раз|рас|с|у|не|ни)?пизд[а-я]*$",
        // бля / блять / блядь / бляд* / бляха excluded in whitelist
        r"^бля$",
        r"^бля[дт][а-я]*$",
        r"^(?:вы|за|на|о|об|от|пере|по|под|при|про|раз|рас|с|у)бляд[а-я]*$",
        // ебат* / ебл* / ебан* / ебну* / ебуч* / ебыр* / заеб* / выеб* / наеб* / долбоеб* / уеб* / съеб* / проеб* / отъеб* / подъеб*
        r"^еб(?:а[а-я]*|л[а-я]*|н[а-я]*|у[а-я]*|ы[а-я]*|и[сш][а-я]*|о[шс][а-я]*)$",
        r"^(?:вы|вз|до|за|из|на|недо|о|об|от|пере|по|под|при|про|раз|рас|с|у|долбо|мозго|козло|осто)[ъь]?еб[а-я]*$",
        // пидор* / пидар*
        r"^пид[оа]р[а-я]*$",
        // мудак / мудил / мудозвон
        r"^муд(?:ак|ач|ил|озв|оеб)[а-я]*$",
        // гандон / гондон
        r"^г[ао]ндон[а-я]*$",
        // залуп*
        r"^залуп[а-я]*$",
        // шлюх*
        r"^шлюх[а-я]*$",
        // еб*ть obfuscated after normalization
        r"^епт[а-я]*$",
    ])
    .expect("valid profanity regex set")
});

/// Detect Russian profanity with homoglyph normalization, obfuscation collapsing,
/// and strict false-positive whitelisting.
/// `skip_byte_ranges` can pass UTF-8 byte ranges of `code`/`pre`/`url` entities to ignore.
pub fn contains_profanity(text: &str, skip_byte_ranges: &[(usize, usize)]) -> bool {
    let cleaned = mask_skipped_ranges(text, skip_byte_ranges);
    let stripped = strip_invisible_chars(&cleaned);

    // Stage 1: inspect individual whitespace-separated tokens
    let raw_words: Vec<&str> = stripped.split_whitespace().collect();
    for raw in &raw_words {
        if is_url_or_mention(raw) {
            continue;
        }
        // Check token with internal punctuation removed (catches "х.у.й", "б_л_я", "п*и*з*д*а")
        let compact = strip_obfuscation_punct(raw);
        if check_normalized_candidate(&compact) {
            return true;
        }
        // Also split on punctuation so "привет,блять!" checks each word separately
        for sub in raw.split(|c: char| !c.is_alphanumeric()) {
            if check_normalized_candidate(sub) {
                return true;
            }
        }
    }

    // Stage 2: merge adjacent 1-2 character fragments ("х у й", "б л я т ь") without merging normal words
    let mut i = 0;
    while i < raw_words.len() {
        let len_i = raw_words[i].chars().filter(|c| c.is_alphanumeric()).count();
        if len_i == 1 {
            let mut joined = String::new();
            let mut count = 0usize;
            while i < raw_words.len() {
                let piece: String = raw_words[i]
                    .chars()
                    .filter(|c| c.is_alphanumeric())
                    .collect();
                if piece.chars().count() == 1 {
                    joined.push_str(&piece);
                    count += 1;
                    i += 1;
                } else {
                    break;
                }
            }
            if count >= 3 && check_normalized_candidate(&joined) {
                return true;
            }
        } else {
            i += 1;
        }
    }

    false
}

fn mask_skipped_ranges(text: &str, ranges: &[(usize, usize)]) -> String {
    if ranges.is_empty() {
        return text.to_owned();
    }
    let mut bytes = text.as_bytes().to_vec();
    for &(start, end) in ranges {
        let s = start.min(bytes.len());
        let e = end.min(bytes.len());
        if s < e {
            for b in &mut bytes[s..e] {
                *b = b' ';
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn strip_invisible_chars(s: &str) -> String {
    s.chars()
        .filter(|&c| {
            !matches!(
                c,
                '\u{200B}'..='\u{200F}'
                    | '\u{FEFF}'
                    | '\u{00AD}'
                    | '\u{0300}'..='\u{036F}'
            )
        })
        .collect()
}

fn is_url_or_mention(tok: &str) -> bool {
    let lower = tok.to_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("www.")
        || lower.starts_with("t.me/")
        || lower.starts_with('@')
        || lower.starts_with('/')
}

fn strip_obfuscation_punct(tok: &str) -> String {
    tok.chars()
        .filter(|c| c.is_alphanumeric() || *c == '@')
        .collect()
}

fn check_normalized_candidate(token: &str) -> bool {
    if token.chars().count() < 3 {
        return false;
    }

    let lowered = token.to_lowercase();
    let has_cyrillic = lowered.chars().any(is_cyrillic);
    let has_latin_or_digit = lowered
        .chars()
        .any(|c| c.is_ascii_alphabetic() || c.is_ascii_digit() || c == '@');

    // Only apply Latin/digit homoglyph mapping when token contains Cyrillic OR looks like short obfuscated translit
    let normalized = if has_cyrillic && has_latin_or_digit {
        map_homoglyphs(&lowered)
    } else if has_cyrillic {
        fold_yo(&lowered)
    } else {
        // Pure Latin/ASCII: map homoglyphs ONLY for exact classic lookalikes (xuy, ebat, etc. won't collide with English)
        let mapped = map_homoglyphs(&lowered);
        if mapped.chars().all(is_cyrillic) {
            mapped
        } else {
            return false;
        }
    };

    let only_cyr: String = normalized.chars().filter(|&c| is_cyrillic(c)).collect();
    if only_cyr.chars().count() < 3 {
        return false;
    }

    let variants = [
        only_cyr.clone(),
        collapse_repeats(&only_cyr, 1),
        collapse_repeats(&only_cyr, 2),
    ];
    for v in &variants {
        if is_whitelisted(v) {
            return false;
        }
    }
    variants.iter().any(|v| MAT_REGEX_SET.is_match(v))
}

fn is_whitelisted(word: &str) -> bool {
    SAFE_STEMS.iter().any(|stem| word.contains(stem))
}

fn is_cyrillic(c: char) -> bool {
    matches!(c, 'а'..='я' | 'ё')
}

fn fold_yo(s: &str) -> String {
    s.chars().map(|c| if c == 'ё' { 'е' } else { c }).collect()
}

fn map_homoglyphs(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'ё' => 'е',
            'a' | '@' => 'а',
            'e' => 'е',
            'o' | '0' => 'о',
            'p' => 'р',
            'c' => 'с',
            'x' => 'х',
            'y' => 'у',
            'k' => 'к',
            'm' => 'м',
            'h' => 'н',
            't' => 'т',
            'b' | '6' => 'б',
            '3' => 'з',
            'u' => 'и',
            'n' => 'п',
            'r' => 'г',
            other => other,
        })
        .collect()
}

fn collapse_repeats(s: &str, max_run: usize) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev: Option<char> = None;
    let mut run = 0usize;
    for ch in s.chars() {
        if Some(ch) == prev {
            run += 1;
        } else {
            prev = Some(ch);
            run = 1;
        }
        if run <= max_run {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_direct_and_obfuscated_russian_mat() {
        assert!(contains_profanity("ну и хуйня", &[]));
        assert!(contains_profanity("бляяяяять что происходит", &[]));
        assert!(contains_profanity("это пиздец полный", &[]));
        assert!(contains_profanity("xуй через латиницу", &[]));
        assert!(contains_profanity("х.у.й через точки", &[]));
        assert!(contains_profanity("б л я т ь по буквам", &[]));
        assert!(contains_profanity("заебало уже", &[]));
        assert!(contains_profanity("отъебись", &[]));
    }

    #[test]
    fn avoids_false_positives_on_innocent_russian_words() {
        let safe_sentences = [
            "Нельзя оскорблять участников чата",
            "Мы употребляем хороший кофе",
            "Корабль плывет, стебель гнется, ансамбль играет",
            "Нужно застраховать автомобиль и подстраховаться",
            "Команда получила мандат и купила хлеб ребенку",
            "Скипидар, таблица, публикация, рубль, дубликат",
            "Вебсаня написал код на Rust и провел вебинар",
            "Психолог, хутор, художник, хурма, бляха, блямба",
            "https://example.com/pizda-test-url @pizdec_bot",
            "страх уйди пожалуйста",
        ];
        for s in safe_sentences {
            assert!(
                !contains_profanity(s, &[]),
                "false positive on safe sentence: {s}"
            );
        }
    }

    #[test]
    fn respects_skipped_code_entity_ranges() {
        let s = "код: `блять` норм";
        let start = s.find('`').unwrap();
        let end = s.rfind('`').unwrap() + 1;
        assert!(!contains_profanity(s, &[(start, end)]));
    }
}
