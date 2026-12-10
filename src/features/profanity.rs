use std::borrow::Cow;
use std::cell::RefCell;
use std::sync::LazyLock;

use regex::RegexSet;

const MASKED_BOUNDARY: char = '\u{001E}';
const FRAGMENT_LIMIT: usize = 12;

const SAFE_EXACT: &[&str] = &["тебе", "небо", "бляха"];
const SAFE_PREFIXES: &[&str] = &[
    "бляшк",
    "блямб",
    "хулиган",
    "наиболее",
    "себе",
    "себя",
    "ебург",
];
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
    "ансамбл",
    "скипидар",
    "подстрах",
    "перестрах",
    "застрах",
    "вебинар",
    "вебсан",
    "требов",
    "потребн",
    "потребу",
    "учебн",
    "лечебн",
];
const LATIN_SAFE_EXACT: &[&str] = &[
    "ebay", "ebpf", "ebola", "ebony", "debian", "debug", "debate", "debut", "disable", "enable",
    "rebased", "reboot", "table", "public", "publish", "push", "build", "proxy", "script", "hub",
    "github", "hello", "hyper", "byte", "ruby", "python", "hue", "web", "pebble", "bubble", "stub",
    "sub", "club", "pub", "cup", "hubs", "hu",
];
const LATIN_SAFE_PREFIXES: &[&str] = &[
    "ebay", "ebpf", "ebola", "ebony", "debian", "debug", "debat", "debut", "publish",
];

static MAT_REGEX_SET: LazyLock<RegexSet> = LazyLock::new(|| {
    RegexSet::new([
        r"^(?:на|по|па|но|о|а|об|от|до|за|при|про|пере|под|вы|вз|раз|рас|с|у|ни|не|сука)?ху[йяеию][а-я]*$",
        r"^хул[ие][а-я]*$",
        r"^(?:о|а|об|от|до|за|на|по|при|про|пере|под|вы|вз|раз|рас|с|у|не|ни|в)?(?:п[ие]зд|писд)[а-я]*$",
        r"^пистец[а-я]*$",
        r"^бля$",
        r"^бля(?:[дт][а-я]*|ц[кт][а-я]*)$",
        r"^блеа[дт][а-я]*$",
        r"^(?:вы|за|на|о|об|от|пере|по|под|при|про|раз|рас|с|у)бляд[а-я]*$",
        r"^еб$",
        r"^еб(?:а(?:[тлншчрскмвгпбдзй][а-я]*)?|л[а-я]*|н[а-я]*|у[а-я]*|ы[а-я]*|и[сш][а-я]*|о[шс][а-я]*|е(?:[тшм][а-я]*|н[ьяеию][а-я]*))$",
        r"^(?:вы|вз|до|за|из|на|недо|о|об|от|пере|по|под|при|про|раз|рас|с|у|долбо|мозго|козло|осто)[ъь]?еб(?:$|[а-гж-ьюя][а-я]*|е[тшмн][а-я]*)$",
        r"^(?:за|ва|на|по|про|от)?иб(?:а(?:ть|л|н|т|ч|ш)|е[тшм])[а-я]*$",
        r"^за(?:и|я)б[аеу][а-я]*$",
        r"^(?:рас|за|о)?пид[оае]?р[а-я]*$",
        r"^педераст[а-я]*$",
        r"^муд(?:ак|ац|ач|ил|л[оаеу]|озв|оеб|н[яие])[а-я]*$",
        r"^г[ао]ндон[а-я]*$",
        r"^(?:под|на|от)?залуп[а-я]*$",
        r"^шлю(?:х[а-я]*|шк[а-я]*)$",
        r"^епт[а-я]*$",
        r"^мандав[оа]ш[а-я]*$",
    ])
    .expect("valid profanity regex set")
});

static LATIN_MAT_REGEX_SET: LazyLock<RegexSet> = LazyLock::new(|| {
    RegexSet::new([
        r"^(?:na|po|pa|za|ni|ne|o|a)?k?hu(?:y[a-z]*|i(?:lo|nya|n[a-z]*))$",
        r"^(?:(?:na|po|pa|o|a)k?|k)hui$",
        r"^(?:o|a)hue[a-z]*$",
        r"^(?:o|a|za|na|po|pri|pro|pere|pod|vy|raz|ras|s|u)?p[ie]zd[a-z]*$",
        r"^bl(?:ya|ia)(?:[dt][a-z]*)?$",
        r"^(?:vy|za|na|o|ob|ot|pere|po|pod|pri|pro|raz|ras|s|u)bl(?:ya|ia)d[a-z]*$",
        r"^(?:za|vy|vi|na|po|pro|pere|pod|ot|ob|raz|s|u|dolbo|mozgo|osto)?[yj']?eb(?:at[a-z]*|al[a-z]*|an[a-z]*|ash[a-z]*|uch[a-z]*|lan[a-z]*|lo|la|ut|is|ys|et|esh)$",
        r"^pid[oa]r[a-z]*$",
        r"^g[ao]ndon[a-z]*$",
        r"^mud(?:ak|il|lo|ozvon)[a-z]*$",
        r"^zalup[a-z]*$",
        r"^shl(?:yu|iu|u)kh[a-z]*$",
    ])
    .expect("valid transliterated profanity regex set")
});

static MASKED_MAT_REGEX_SET: LazyLock<RegexSet> = LazyLock::new(|| {
    RegexSet::new([
        r"^(?:на|по|па|о|а|за|ни|не)?х\*[йяеию][а-я]*$",
        r"^бл\*(?:ть|дь|т|д|д[иауоес][а-я]*)$",
        r"^(?:[оа]?)п\*зд[а-я]*$",
        r"^(?:за|вы|на|по|про|пере|под|от|у|с|долбо)?[ъь]?(?:еб\*т[а-я]*|е\*а[лтнчш][а-я]*|еб\*н[а-я]*|еб\*ш[а-я]*|за\*б[а-я]*|вы\*б[а-я]*|на\*б[а-я]*|про\*б[а-я]*|у\*б[а-я]*)$",
        r"^п\*д[оа]?р[а-я]*$",
        r"^г[ао]нд\*н[а-я]*$",
        r"^шл\*х[а-я]*$",
    ])
    .expect("valid masked profanity regex set")
});

thread_local! {
    static SCRATCH: RefCell<ProfanityScratch> = RefCell::default();
}

#[derive(Default)]
struct ProfanityScratch {
    masked: Vec<u8>,
    stripped: String,
    fragments: FragmentRun,
    candidate: CandidateScratch,
}

#[derive(Default)]
struct CandidateScratch {
    lowered: String,
    mapped: String,
    collapsed1: String,
    collapsed2: String,
}

/// Detect Russian profanity, ignoring the supplied UTF-8 byte ranges for Telegram entities.
pub fn contains_profanity(text: &str, skip_byte_ranges: &[(usize, usize)]) -> bool {
    SCRATCH.with_borrow_mut(|scratch| {
        let cleaned = mask_skipped_ranges(text, skip_byte_ranges, &mut scratch.masked);
        let stripped = strip_invisible_and_combining(&cleaned, &mut scratch.stripped);
        let run = &mut scratch.fragments;
        let candidate = &mut scratch.candidate;

        run.clear();
        for segment in stripped.split(MASKED_BOUNDARY) {
            for raw in segment
                .split(|c: char| c.is_whitespace() || c == '\u{2800}')
                .filter(|s| !s.is_empty())
            {
                if is_url_or_mention(raw) {
                    if run.flush(candidate) {
                        return true;
                    }
                    continue;
                }

                if check_token(raw, candidate) {
                    return true;
                }

                let alnum_chars = raw
                    .chars()
                    .map(fold_fancy_char)
                    .filter(|c| c.is_alphanumeric())
                    .count();
                if run.accepts(alnum_chars) {
                    if run.frag_count == FRAGMENT_LIMIT {
                        if run.matches(candidate) {
                            return true;
                        }
                        run.drop_first();
                    }
                    run.push(raw, alnum_chars);
                } else if run.flush(candidate) {
                    return true;
                }
            }
            if run.flush(candidate) {
                return true;
            }
        }
        false
    })
}

#[derive(Default)]
struct FragmentRun {
    frag_buf: String,
    frag_ends: [usize; FRAGMENT_LIMIT],
    frag_lens: [usize; FRAGMENT_LIMIT],
    frag_count: usize,
}

impl FragmentRun {
    fn clear(&mut self) {
        self.frag_buf.clear();
        self.frag_count = 0;
    }

    fn accepts(&self, len: usize) -> bool {
        (1..=3).contains(&len)
            || (len == 4 && self.frag_count > 0 && self.frag_lens[self.frag_count - 1] <= 2)
    }

    fn push(&mut self, raw: &str, len: usize) {
        self.frag_buf.extend(
            raw.chars()
                .map(fold_fancy_char)
                .filter(|&c| is_candidate_char(c)),
        );
        self.frag_ends[self.frag_count] = self.frag_buf.len();
        self.frag_lens[self.frag_count] = len;
        self.frag_count += 1;
    }

    fn drop_first(&mut self) {
        let end = self.frag_ends[0];
        self.frag_buf.drain(..end);
        self.frag_ends.copy_within(1.., 0);
        self.frag_lens.copy_within(1.., 0);
        self.frag_count -= 1;
        for offset in &mut self.frag_ends[..self.frag_count] {
            *offset -= end;
        }
    }

    fn flush(&mut self, scratch: &mut CandidateScratch) -> bool {
        let found = self.matches(scratch);
        self.clear();
        found
    }

    fn matches(&self, scratch: &mut CandidateScratch) -> bool {
        let mut start = 0;
        for i in 0..self.frag_count.saturating_sub(1) {
            let middle = self.frag_ends[i];
            for j in i + 1..self.frag_count {
                let end = self.frag_ends[j];
                if j == i + 1 {
                    let (left_len, right_len) = (self.frag_lens[i], self.frag_lens[j]);
                    if !(left_len <= 2 || right_len <= 2 || (left_len <= 3 && right_len <= 3)) {
                        continue;
                    }
                    if is_safe_split(&self.frag_buf[start..middle], &self.frag_buf[middle..end]) {
                        // Keep following words out of phrases such as «за лупу».
                        if right_len > 3 {
                            break;
                        }
                        continue;
                    }
                }
                if check_candidate(&self.frag_buf[start..end], scratch) {
                    return true;
                }
            }
            start = middle;
        }
        false
    }
}

fn is_safe_split(left: &str, right: &str) -> bool {
    let left = left.chars().flat_map(char::to_lowercase);
    let right = right.chars().flat_map(char::to_lowercase);
    (left.clone().eq("за".chars()) && right.clone().take(3).eq("луп".chars()))
        || (left.eq("от".chars()) && right.take(3).eq("теб".chars()))
}

fn mask_skipped_ranges<'a>(
    text: &'a str,
    ranges: &[(usize, usize)],
    bytes: &'a mut Vec<u8>,
) -> Cow<'a, str> {
    if ranges.is_empty() {
        return Cow::Borrowed(text);
    }
    bytes.clear();
    bytes.extend_from_slice(text.as_bytes());
    for &(start, end) in ranges {
        let mut s = start.min(text.len());
        let mut e = end.min(text.len());
        while !text.is_char_boundary(s) {
            s -= 1;
        }
        while !text.is_char_boundary(e) {
            e -= 1;
        }
        if s < e {
            bytes[s..e].fill(b' ');
            bytes[s] = MASKED_BOUNDARY as u8;
        }
    }
    Cow::Borrowed(std::str::from_utf8(bytes).expect("mask preserves UTF-8"))
}

fn is_invisible_or_combining(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}'..='\u{1160}' | '\u{180E}'
        | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}'
        | '\u{3164}' | '\u{FE00}'..='\u{FE0F}' | '\u{FEFF}' | '\u{FFA0}'
        | '\u{E0000}'..='\u{E007F}' | '\u{E0100}'..='\u{E01EF}'
        | '\u{0000}'..='\u{0008}' | '\u{000B}'..='\u{000C}' | '\u{000E}'..='\u{001D}'
        | '\u{001F}' | '\u{007F}' | '\u{0300}'..='\u{036F}' | '\u{0483}'..='\u{0489}'
        | '\u{1AB0}'..='\u{1AFF}' | '\u{1DC0}'..='\u{1DFF}' | '\u{20D0}'..='\u{20FF}'
        | '\u{FE20}'..='\u{FE2F}'
    )
}

fn strip_invisible_and_combining<'a>(s: &'a str, out: &'a mut String) -> Cow<'a, str> {
    if !s
        .bytes()
        .any(|b| b >= 0xC2 || (b.is_ascii_control() && !matches!(b, b'\t' | b'\n' | b'\r' | 0x1E)))
        || !s.chars().any(is_invisible_or_combining)
    {
        return Cow::Borrowed(s);
    }
    out.clear();
    for c in s.chars() {
        if c == '\u{0306}' {
            if out.ends_with('и') {
                out.pop();
                out.push('й');
            } else if out.ends_with('И') {
                out.pop();
                out.push('Й');
            }
        } else if !is_invisible_or_combining(c) {
            out.push(c);
        }
    }
    Cow::Borrowed(out)
}

fn starts_with_ascii_ci(s: &str, prefix: &str) -> bool {
    s.as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn is_url_or_mention(tok: &str) -> bool {
    let tok = tok.trim_start_matches(['(', '[', '{', '"', '\'', '«']);
    matches!(tok.as_bytes().first(), Some(b'@' | b'/'))
        || ["http://", "https://", "www.", "t.me/"]
            .iter()
            .any(|prefix| starts_with_ascii_ci(tok, prefix))
}

fn fold_fancy_char(c: char) -> char {
    let code = c as u32;
    let folded = match c {
        '\u{FF01}'..='\u{FF5E}' => code - 0xFEE0,
        '\u{24B6}'..='\u{24CF}' => code - 0x24B6 + u32::from('A'),
        '\u{24D0}'..='\u{24E9}' => code - 0x24D0 + u32::from('a'),
        '\u{2460}'..='\u{2468}' => code - 0x2460 + u32::from('1'),
        '\u{24EA}' => u32::from('0'),
        '\u{1F130}'..='\u{1F149}' => code - 0x1F130 + u32::from('A'),
        '\u{1F150}'..='\u{1F169}' => code - 0x1F150 + u32::from('A'),
        '🅰' => return 'a',
        '🅱' => return 'b',
        '🅾' => return 'o',
        '🅿' => return 'p',
        'ℎ' => return 'h',
        'ℓ' => return 'l',
        'ℬ' => return 'b',
        'ℰ' => return 'e',
        'ℱ' => return 'f',
        'ℋ' => return 'h',
        'ℐ' => return 'i',
        'ℛ' => return 'r',
        '\u{1D400}'..='\u{1D6A3}' if c.is_alphabetic() => {
            let offset = (code - 0x1D400) % 52;
            if offset < 26 {
                u32::from('A') + offset
            } else {
                u32::from('a') + offset - 26
            }
        }
        _ => return c,
    };
    char::from_u32(folded).unwrap_or(c)
}

fn is_cyrillic(c: char) -> bool {
    matches!(c, '\u{0400}'..='\u{052F}' | '\u{1C80}'..='\u{1C8F}' | '\u{A640}'..='\u{A69F}')
}

fn map_cyrillic_visual(c: char) -> char {
    match c {
        'R' => 'я',
        'ё' | 'є' | 'e' | 'ε' | '€' => 'е',
        'і' | 'ї' | 'ӏ' | 'ι' | 'i' | 'u' | '1' | '!' | '|' | 'ј' => 'и',
        'ґ' | 'g' | 'r' => 'г',
        'ў' | 'y' | 'υ' => 'у',
        'α' | 'a' | '@' | 'ә' => 'а',
        'o' | '0' | 'ο' | 'ө' => 'о',
        'p' | 'ρ' => 'р',
        'c' | 'ς' | 'ҫ' | 's' | '$' => 'с',
        'x' | 'χ' | 'ҳ' => 'х',
        'k' | 'κ' | 'қ' => 'к',
        'm' | 'μ' => 'м',
        'h' | 'η' | 'һ' => 'н',
        't' | 'τ' => 'т',
        'b' | '6' | 'β' => 'б',
        'n' => 'п',
        'd' => 'д',
        'z' | '3' | 'ѕ' => 'з',
        'v' => 'в',
        'w' => 'ш',
        '9' => 'я',
        '4' => 'ч',
        _ => c,
    }
}

fn is_candidate_char(c: char) -> bool {
    c.is_alphanumeric() || is_wildcard(c) || matches!(c, '@' | '!' | '|' | '$' | '€')
}

fn is_wildcard(c: char) -> bool {
    matches!(c, '*' | '#' | '?' | '%')
}

fn safe_latin(word: &str) -> bool {
    LATIN_SAFE_EXACT.contains(&word) || LATIN_SAFE_PREFIXES.iter().any(|p| word.starts_with(p))
}

fn matches_mat(word: &str, has_cyrillic: bool) -> bool {
    if !has_cyrillic && word == "еб" {
        return false;
    }
    // Common words used as prefixes can be glued directly to a profanity root.
    if ["веб", "себе", "себя", "хлеб"].iter().any(|prefix| {
        word.strip_prefix(prefix)
            .is_some_and(|tail| tail != "еб" && MAT_REGEX_SET.is_match(tail))
    }) {
        return true;
    }
    !SAFE_EXACT.contains(&word)
        && !SAFE_PREFIXES.iter().any(|p| word.starts_with(p))
        && !SAFE_STEMS.iter().any(|stem| word.contains(stem))
        && MAT_REGEX_SET.is_match(word)
}

fn check_token(raw: &str, scratch: &mut CandidateScratch) -> bool {
    if check_candidate(raw, scratch) {
        return true;
    }
    for part in raw.split(|c| !is_candidate_char(fold_fancy_char(c))) {
        if (part != raw && check_candidate(part, scratch))
            || part
                .split(|c| !fold_fancy_char(c).is_alphanumeric())
                .any(|sub| sub != part && check_candidate(sub, scratch))
        {
            return true;
        }
    }
    false
}

fn check_candidate(token: &str, scratch: &mut CandidateScratch) -> bool {
    if token.len() < 2 {
        return false;
    }
    let token = token.trim_matches(|c: char| !fold_fancy_char(c).is_alphanumeric());
    let has_cyrillic = token.chars().any(is_cyrillic);
    scratch.lowered.clear();
    for c in token.chars().map(fold_fancy_char) {
        if c == 'R' && has_cyrillic {
            scratch.lowered.push(c);
        } else {
            scratch.lowered.extend(c.to_lowercase());
        }
    }
    let lowered = &scratch.lowered;
    if lowered.len() < 2 {
        return false;
    }

    if !has_cyrillic {
        let latin = if let Some(tail) = lowered.strip_prefix("6l") {
            scratch.mapped.clear();
            scratch.mapped.push_str("bl");
            scratch.mapped.push_str(tail);
            scratch.mapped.as_str()
        } else {
            lowered
        };
        let pure_latin = latin.bytes().all(|b| b.is_ascii_lowercase() || b == b'\'');
        if pure_latin {
            if safe_latin(latin) {
                return false;
            }
            if matches_variants(
                latin,
                &mut scratch.collapsed1,
                &mut scratch.collapsed2,
                |word| !safe_latin(word) && LATIN_MAT_REGEX_SET.is_match(word),
            ) {
                return true;
            }
            // ASCII letters alone need an explicit visual spelling before the Cyrillic pass.
            if !lowered
                .strip_prefix('x')
                .and_then(|tail| tail.strip_suffix('u'))
                .is_some_and(|middle| !middle.is_empty() && middle.bytes().all(|b| b == b'y'))
            {
                return false;
            }
        }
    }

    let mapped = &mut scratch.mapped;
    let mut wildcard = false;
    let mut letters = 0;
    mapped.clear();
    for c in lowered.chars() {
        if is_wildcard(c) {
            wildcard = true;
            if !mapped.ends_with('*') {
                mapped.push('*');
            }
            continue;
        }
        let ch = map_cyrillic_visual(c);
        if is_cyrillic(ch) {
            letters += 1;
            mapped.push(ch);
        } else if c.is_alphanumeric() {
            return false;
        }
    }
    if wildcard && letters >= 2 && MASKED_MAT_REGEX_SET.is_match(mapped.trim_matches('*')) {
        return true;
    }
    mapped.retain(|c| c != '*');
    if matches_variants(
        mapped,
        &mut scratch.collapsed1,
        &mut scratch.collapsed2,
        |word| matches_mat(word, has_cyrillic),
    ) {
        return true;
    }

    if has_cyrillic {
        for (from, to) in [('u', 'у'), ('4', 'а'), ('$', 'з'), ('s', 'з')] {
            if lowered.contains(from) {
                mapped.clear();
                mapped.extend(
                    lowered
                        .chars()
                        .map(|c| {
                            if c == from {
                                to
                            } else {
                                map_cyrillic_visual(c)
                            }
                        })
                        .filter(|&c| is_cyrillic(c)),
                );
                if matches_variants(
                    mapped,
                    &mut scratch.collapsed1,
                    &mut scratch.collapsed2,
                    |word| matches_mat(word, true),
                ) {
                    return true;
                }
            }
        }
    }
    false
}

fn matches_variants(
    word: &str,
    collapsed1: &mut String,
    collapsed2: &mut String,
    matches: impl Fn(&str) -> bool,
) -> bool {
    if matches(word) {
        return true;
    }
    if !word.as_bytes().windows(2).any(|pair| pair[0] == pair[1]) && word.is_ascii() {
        return false;
    }
    collapsed1.clear();
    collapsed2.clear();
    let mut prev = None;
    let mut repeat = false;
    for c in word.chars() {
        if prev == Some(c) {
            if !repeat {
                collapsed2.push(c);
                repeat = true;
            }
        } else {
            collapsed1.push(c);
            collapsed2.push(c);
            prev = Some(c);
            repeat = false;
        }
    }
    (collapsed1.len() < word.len() && matches(collapsed1))
        || (collapsed2.len() < word.len() && matches(collapsed2))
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
    fn detects_unicode_visual_leet_masked_and_split_forms() {
        let obfuscated = [
            "х\u{0301}уи\u{0306}",
            "ХУИ\u{0306}",
            "х\u{200B}у\u{202E}й",
            "х\u{2800}у\u{2800}й",
            "х\u{E0100}у\u{E007F}й",
            "ху\u{0483}й",
            "pi\u{0007}zdec",
            "χуй",
            "хўй",
            "пїзда",
            "𝘅уй",
            "ｘуй",
            "ⓧуй",
            "🅱ля",
            "🅇уй",
            "🅧уй",
            "ℰбать",
            "хuй",
            "п!зда",
            "п|зда",
            "пи$да",
            "пиsда",
            "еб4ть",
            "блRть",
            "6ля",
            "бля!",
            "х*й",
            "бл*ть",
            "п*здец",
            "еб*ть",
            "х##й",
            "бл%ть",
            "п?здец",
            "pizdec",
            "blyat",
            "nahuy",
            "nahui",
            "pohui",
            "khui",
            "zaebal",
            "pidor",
            "xyu",
            "xyyyu",
            "6lya",
            "n1zda",
            "e6at",
            "ху й",
            "х уй",
            "бл я",
            "бл ять",
            "пи здец",
            "га ндон",
            "му дак",
            "шл юха",
            "за лу па",
            "за луп а",
            "б л я т ь",
            "0 0 0 0 0 0 0 0 0 0 0 0 0 пи здец",
            "вебхуй",
            "себепизда",
            "хлебхуй",
            "вебху-у-уй",
            "привет,х*й",
            "привет,п!зда",
            "привет!хуй",
            "себяхуй",
            "еб",
            "паxуй",
            "пистец",
        ];
        for s in obfuscated {
            assert!(contains_profanity(s, &[]), "missed {s:?}");
        }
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
            "страх\u{2800}уйди",
            "за лупу, за лупой, ЗА ЛУПУ",
            "за лупу и линзу",
            "в Ебурге",
            "из Ебурга",
            "hui",
            "huilometer",
            "ebeshow",
            "ebay ebpf ebola ebony debian debug debate debut disable enable",
            "rebased reboot table public publish push build proxy script hub github hello hyper",
            "byte ruby python hue web pebble bubble stub sub club pub cup hubs hu",
            "себе себя тебе наиболее блеять екатеринбург велосипед логопед педиатр",
            "от тебя",
            "ОТ ТЕБЯ",
            "себе-то",
            "себя-то",
            "себялюбие",
            "мандат мандарин скипидар художник хутор хурма бляха",
            "🇽🇾🇺",
            "по*иск",
            "х https://example.com у й",
            "х @user у й",
            "х /command у й",
            "х \u{001E} у й",
            "х . у й",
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
        assert!(!contains_profanity("хкод уй", &[(3, 8)]));
        assert!(!contains_profanity("ххуйуй", &[(2, 8)]));
        assert!(!contains_profanity("хуXй", &[(4, 5)]));
        assert!(!contains_profanity("хуй", &[(1, usize::MAX)]));
        assert!(contains_profanity("хуй код", &[(7, 9), (8, 11)]));
    }
}
