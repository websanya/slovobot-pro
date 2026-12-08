use std::borrow::Cow;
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

    let mut scratch = CandidateScratch::default();
    let mut single_char_run = String::new();
    let mut single_char_count = 0usize;

    for raw in stripped.split_whitespace() {
        // Track runs of 1-alphanumeric tokens inline (Stage 2: "х у й", "б л я т ь") without Vec<&str>
        let mut alnum_iter = raw.chars().filter(|c| c.is_alphanumeric());
        let first_alnum = alnum_iter.next();
        let second_alnum = alnum_iter.next();
        if let (Some(ch), None) = (first_alnum, second_alnum) {
            single_char_run.push(ch);
            single_char_count += 1;
        } else {
            if single_char_count >= 3 && check_normalized_candidate(&single_char_run, &mut scratch)
            {
                return true;
            }
            single_char_run.clear();
            single_char_count = 0;
        }

        if is_url_or_mention(raw) {
            continue;
        }

        // Check token with internal punctuation removed (catches "х.у.й", "б_л_я", "п*и*з*д*а")
        let has_punct = !raw.chars().all(|c| c.is_alphanumeric() || c == '@');
        if has_punct {
            scratch.compact.clear();
            for c in raw.chars() {
                if c.is_alphanumeric() || c == '@' {
                    scratch.compact.push(c);
                }
            }
            // Take compact out briefly or pass via split scratch fields
            let compact_match = {
                let tok = std::mem::take(&mut scratch.compact);
                let res = check_normalized_candidate(&tok, &mut scratch);
                scratch.compact = tok;
                res
            };
            if compact_match {
                return true;
            }
            // Also split on punctuation so "привет,блять!" checks each word separately
            for sub in raw.split(|c: char| !c.is_alphanumeric()) {
                if check_normalized_candidate(sub, &mut scratch) {
                    return true;
                }
            }
        } else if check_normalized_candidate(raw, &mut scratch) {
            return true;
        }
    }

    single_char_count >= 3 && check_normalized_candidate(&single_char_run, &mut scratch)
}

#[derive(Default)]
struct CandidateScratch {
    compact: String,
    lowered: String,
    only_cyr: String,
    collapsed1: String,
    collapsed2: String,
}

fn mask_skipped_ranges<'a>(text: &'a str, ranges: &[(usize, usize)]) -> Cow<'a, str> {
    if ranges.is_empty() {
        return Cow::Borrowed(text);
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
    Cow::Owned(String::from_utf8_lossy(&bytes).into_owned())
}

#[inline]
fn is_invisible_char(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'..='\u{200F}' | '\u{FEFF}' | '\u{00AD}' | '\u{0300}'..='\u{036F}'
    )
}

fn strip_invisible_chars(s: &str) -> Cow<'_, str> {
    if !s.bytes().any(|b| b >= 0xC2) || !s.chars().any(is_invisible_char) {
        return Cow::Borrowed(s);
    }
    Cow::Owned(s.chars().filter(|&c| !is_invisible_char(c)).collect())
}

#[inline]
fn starts_with_ascii_ci(s: &str, prefix: &str) -> bool {
    s.as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn is_url_or_mention(tok: &str) -> bool {
    let b = tok.as_bytes();
    if matches!(b.first(), Some(b'@' | b'/')) {
        return true;
    }
    starts_with_ascii_ci(tok, "http://")
        || starts_with_ascii_ci(tok, "https://")
        || starts_with_ascii_ci(tok, "www.")
        || starts_with_ascii_ci(tok, "t.me/")
}

fn check_normalized_candidate(token: &str, scratch: &mut CandidateScratch) -> bool {
    // Any token with < 3 bytes has < 3 chars
    if token.len() < 3 || token.chars().take(3).count() < 3 {
        return false;
    }

    scratch.lowered.clear();
    let mut has_cyrillic = false;
    let mut has_latin_or_digit = false;
    for c in token.chars() {
        for lc in c.to_lowercase() {
            if is_cyrillic(lc) {
                has_cyrillic = true;
            } else if lc.is_ascii_alphabetic() || lc.is_ascii_digit() || lc == '@' {
                has_latin_or_digit = true;
            }
            scratch.lowered.push(lc);
        }
    }

    scratch.only_cyr.clear();
    let mut cyr_count = 0usize;
    let mut max_run = 0usize;
    let mut cur_run = 0usize;
    let mut prev_ch: Option<char> = None;

    if has_cyrillic && has_latin_or_digit {
        for c in scratch.lowered.chars() {
            let mapped = map_homoglyph_char(c);
            if is_cyrillic(mapped) {
                scratch.only_cyr.push(mapped);
                cyr_count += 1;
                if Some(mapped) == prev_ch {
                    cur_run += 1;
                } else {
                    prev_ch = Some(mapped);
                    cur_run = 1;
                }
                if cur_run > max_run {
                    max_run = cur_run;
                }
            }
        }
    } else if has_cyrillic {
        for c in scratch.lowered.chars() {
            let folded = if c == 'ё' { 'е' } else { c };
            if is_cyrillic(folded) {
                scratch.only_cyr.push(folded);
                cyr_count += 1;
                if Some(folded) == prev_ch {
                    cur_run += 1;
                } else {
                    prev_ch = Some(folded);
                    cur_run = 1;
                }
                if cur_run > max_run {
                    max_run = cur_run;
                }
            }
        }
    } else {
        // Pure Latin/ASCII: map homoglyphs ONLY when every char maps cleanly to Cyrillic
        for c in scratch.lowered.chars() {
            let mapped = map_homoglyph_char(c);
            if !is_cyrillic(mapped) {
                return false;
            }
            scratch.only_cyr.push(mapped);
            cyr_count += 1;
            if Some(mapped) == prev_ch {
                cur_run += 1;
            } else {
                prev_ch = Some(mapped);
                cur_run = 1;
            }
            if cur_run > max_run {
                max_run = cur_run;
            }
        }
    }

    if cyr_count < 3 {
        return false;
    }

    if is_whitelisted(&scratch.only_cyr) {
        return false;
    }

    let has_c1 = max_run >= 2;
    if has_c1 {
        collapse_repeats_into(&scratch.only_cyr, 1, &mut scratch.collapsed1);
        if is_whitelisted(&scratch.collapsed1) {
            return false;
        }
    }

    let has_c2 = max_run >= 3;
    if has_c2 {
        collapse_repeats_into(&scratch.only_cyr, 2, &mut scratch.collapsed2);
        if is_whitelisted(&scratch.collapsed2) {
            return false;
        }
    }

    if MAT_REGEX_SET.is_match(&scratch.only_cyr) {
        return true;
    }
    if has_c1 && MAT_REGEX_SET.is_match(&scratch.collapsed1) {
        return true;
    }
    has_c2 && MAT_REGEX_SET.is_match(&scratch.collapsed2)
}

fn is_whitelisted(word: &str) -> bool {
    SAFE_STEMS.iter().any(|stem| word.contains(stem))
}

#[inline]
fn is_cyrillic(c: char) -> bool {
    matches!(c, 'а'..='я' | 'ё')
}

#[inline]
fn map_homoglyph_char(c: char) -> char {
    match c {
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
    }
}

fn collapse_repeats_into(s: &str, max_run: usize, out: &mut String) {
    out.clear();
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
