use crate::db::quotes::QuoteSettings;
use crate::render::{QuoteBackdrop, QuoteBubbleStyle};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotCommand {
    Start,
    Help,
    Commands,
    Stat,
    Me,
    Top,
    HotThreads,
    Toxic,
    NofuckChallenge,
    Rating,
    RatingCommands,
    RatingSwitch,
    RatingMute,
    Anek,
    AiAnek,
    Gif,
    Gfi,
    GifOff,
    Sfi,
    Sif,
    Rule,
    Quote,
    QuoteSave,
    QuoteDelete,
    QuotePack,
    QuotePosition,
    QuoteTop,
    QuoteSettings,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCommand {
    pub kind: BotCommand,
    pub args: String,
}

/// Unified command parser supporting ASCII, Cyrillic (/анек, /иа), and emoji (/🔥) commands,
/// plus optional `@bot_username` suffix filtering.
pub fn parse_command(text: &str, bot_username: &str) -> Option<ParsedCommand> {
    let trimmed = text.trim();
    let without_slash = trimmed.strip_prefix('/')?;
    if without_slash.is_empty() {
        return None;
    }

    let mut split = without_slash.splitn(2, char::is_whitespace);
    let head = split.next()?.trim();
    let args = split.next().unwrap_or("").trim().to_owned();

    let (cmd_raw, mention) = match head.split_once('@') {
        Some((c, m)) => (c, Some(m)),
        None => (head, None),
    };

    if let Some(m) = mention
        && !bot_username.is_empty()
        && !m.eq_ignore_ascii_case(bot_username)
    {
        return None;
    }

    let cmd = cmd_raw.to_lowercase();
    let kind = match cmd.as_str() {
        "start" => BotCommand::Start,
        "help" => BotCommand::Help,
        "commands" => BotCommand::Commands,
        "stat" => BotCommand::Stat,
        "me" => BotCommand::Me,
        "top" => BotCommand::Top,
        "🔥" | "hot" => BotCommand::HotThreads,
        "toxic" => BotCommand::Toxic,
        "nofuck_challenge" => BotCommand::NofuckChallenge,
        "rating" => BotCommand::Rating,
        "rating_commands" => BotCommand::RatingCommands,
        "rating_switch" => BotCommand::RatingSwitch,
        "rating_mute" => BotCommand::RatingMute,
        "anek" | "anekdot" | "анек" | "анекдот" => BotCommand::Anek,
        "ia" | "ianek" | "iianek" | "iianekdot" | "иа" | "ианек" | "иианек" | "иианекдот" => {
            BotCommand::AiAnek
        }
        "gif" => BotCommand::Gif,
        "gfi" => BotCommand::Gfi,
        "gif_off" => BotCommand::GifOff,
        "sfi" => BotCommand::Sfi,
        "sif" => BotCommand::Sif,
        "rule" => BotCommand::Rule,
        "q" => BotCommand::Quote,
        "qs" => BotCommand::QuoteSave,
        "qd" => BotCommand::QuoteDelete,
        "qpack" => BotCommand::QuotePack,
        "qpos" => BotCommand::QuotePosition,
        "qtop" | "stickertop" | "top_stickers" => BotCommand::QuoteTop,
        "qsettings" => BotCommand::QuoteSettings,
        _ => return None,
    };

    Some(ParsedCommand { kind, args })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuoteFlagOutput {
    Sticker,
    PngDocument,
    BackdropPhoto,
    StoryPhoto,
}

#[derive(Debug, Clone, PartialEq)]
pub struct QuoteFlags {
    /// Positive => target message + below; Negative => target message + above.
    pub count: i32,
    pub include_reply: bool,
    pub include_media: bool,
    pub text_only: bool,
    pub smart_crop: bool,
    pub output_mode: QuoteFlagOutput,
    pub style: QuoteBubbleStyle,
    pub backdrop: QuoteBackdrop,
    pub scale: f32,
}

/// Parse `/q` command flags:
/// - `N` / `-N` (multi-message forward/backward)
/// - `r` / `reply`
/// - `m` / `media`
/// - `t` / `text` (text only, force disable media)
/// - `c` / `crop`
/// - `p` / `png` (transparent PNG document)
/// - `i` / `img` (photo card on decorative backdrop)
/// - `s` / `stories` (9:16 vertical Telegram Stories photo)
/// - `webp` / `sticker` (force WebP sticker)
/// - `glass` / `classic` (bubble style override)
/// - `aurora` / `mesh` / `doodle` (backdrop override)
/// - `s<float>` (scale factor 1.0..=4.0)
/// - Compact combinations like `rp`, `mr`, `rmc`, `rt`, `is`
pub fn parse_quote_flags(args: &str, defaults: &QuoteSettings, max_messages: usize) -> QuoteFlags {
    let default_output = if defaults.output_format.eq_ignore_ascii_case("png") {
        QuoteFlagOutput::PngDocument
    } else if defaults.output_format.eq_ignore_ascii_case("img")
        || defaults.output_format.eq_ignore_ascii_case("image")
    {
        QuoteFlagOutput::BackdropPhoto
    } else {
        QuoteFlagOutput::Sticker
    };

    let mut flags = QuoteFlags {
        count: 1,
        include_reply: defaults.include_reply,
        include_media: defaults.include_media,
        text_only: false,
        smart_crop: defaults.smart_crop,
        output_mode: default_output,
        style: QuoteBubbleStyle::from_db(&defaults.bubble_style),
        backdrop: QuoteBackdrop::from_db(&defaults.backdrop_style),
        scale: defaults.scale.clamp(1.0, 4.0),
    };

    let max_n = (max_messages as i32).max(1);

    for raw in args.split_whitespace() {
        let tok = raw.trim().to_lowercase();
        if tok.is_empty() {
            continue;
        }
        if let Ok(n) = tok.parse::<i32>()
            && n != 0
        {
            flags.count = n.clamp(-max_n, max_n);
            continue;
        }
        if let Some(rest) = tok.strip_prefix('s')
            && !rest.is_empty()
            && let Ok(sc) = rest.parse::<f32>()
            && sc.is_finite()
        {
            flags.scale = sc.clamp(1.0, 4.0);
            continue;
        }
        match tok.as_str() {
            "r" | "reply" => flags.include_reply = true,
            "m" | "media" => {
                flags.include_media = true;
                flags.text_only = false;
            }
            "t" | "text" => {
                flags.text_only = true;
                flags.include_media = false;
                flags.smart_crop = false;
            }
            "c" | "crop" => {
                flags.include_media = true;
                flags.text_only = false;
                flags.smart_crop = true;
            }
            "p" | "png" => flags.output_mode = QuoteFlagOutput::PngDocument,
            "i" | "img" | "image" => flags.output_mode = QuoteFlagOutput::BackdropPhoto,
            "s" | "story" | "stories" => flags.output_mode = QuoteFlagOutput::StoryPhoto,
            "webp" | "sticker" => flags.output_mode = QuoteFlagOutput::Sticker,
            "glass" => flags.style = QuoteBubbleStyle::Glass,
            "classic" => flags.style = QuoteBubbleStyle::Classic,
            "aurora" => flags.backdrop = QuoteBackdrop::Aurora,
            "mesh" => flags.backdrop = QuoteBackdrop::Mesh,
            "doodle" => flags.backdrop = QuoteBackdrop::Doodle,
            other => {
                if other.len() >= 2
                    && other.len() <= 6
                    && other
                        .chars()
                        .all(|c| matches!(c, 'r' | 'm' | 'c' | 'p' | 'i' | 't' | 's'))
                {
                    for c in other.chars() {
                        match c {
                            'r' => flags.include_reply = true,
                            'm' => {
                                flags.include_media = true;
                                flags.text_only = false;
                            }
                            't' => {
                                flags.text_only = true;
                                flags.include_media = false;
                                flags.smart_crop = false;
                            }
                            'c' => {
                                flags.include_media = true;
                                flags.text_only = false;
                                flags.smart_crop = true;
                            }
                            'p' => flags.output_mode = QuoteFlagOutput::PngDocument,
                            'i' => flags.output_mode = QuoteFlagOutput::BackdropPhoto,
                            's' => flags.output_mode = QuoteFlagOutput::StoryPhoto,
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    flags
}

pub fn parse_batch_count(args: &str) -> i64 {
    args.split_whitespace()
        .next()
        .and_then(|s| s.parse::<i64>().ok())
        .map(|n| n.clamp(1, 12))
        .unwrap_or(1)
}

pub fn group_commands_text(rule_enabled: bool) -> String {
    let rule_line = if rule_enabled {
        "\n/rule — аудиовыпуск «Говорим по-русски» (в ЛС)"
    } else {
        ""
    };
    format!(
        "<b>В чате доступны следующие команды 📋</b>\n\n\
         <b>Статистика и история</b>\n\
         /stat — общая статистика чата\n\
         /me — моя активность и лексикон в чате\n\
         /top — топ-100 самых частых слов чата\n\
         /🔥 — самые обсуждаемые треды за последние 24 часа\n\n\
         <b>Репутация</b>\n\
         Ответьте на сообщение участника: + / 👍 — повысить, - / 👎 — понизить; число от -10 до 10 (за минусование списывается своя репутация, кулдаун растет от шага).\n\
         /rating — рейтинг участников чата\n\
         /rating_switch — вкл/выкл уведомления о репутации (админ)\n\
         /rating_commands — посмотреть/настроить слова и эмодзи рейтинга\n\
         /rating_mute — не упоминать меня при изменении репутации\n\n\
         <b>Токсик и «Без мата»</b>\n\
         /toxic — кто сейчас токсик чата (ответьте «Токсик» на сообщение, чтобы передать корону; есть шанс осечки, заражения и 1% сбить корону)\n\
         /nofuck_challenge — вызов «Без мата» и таблица рекордов чата\n\n\
         <b>Цитаты и стикерпаки (QuotLy)</b>\n\
         /q — сделать цитату в стиле glass (флаги: <code>N</code> / <code>-N</code>, <code>r</code> ответ, <code>m</code> медиа, <code>t</code> только текст, <code>c</code> обрезка, <code>p</code> PNG, <code>i</code> фото на фоне, <code>s</code> 9:16 Stories, <code>s2.5</code> масштаб; поддерживается частичное цитирование в рамке)\n\
         /qtop [7d|30d|pack|packs] — топ самых используемых стикеров группы\n\
         /qs [эмодзи] — сохранить стикер, фото или цитату в стикерпак чата (админ)\n\
         /qd — удалить стикер из пака чата (админ)\n\
         /qpos &lt;номер&gt; — переместить стикер в паке чата (админ)\n\
         /qpack — стикерпаки чата: список, <code>rename</code>, <code>use</code>, <code>new</code>, <code>link</code>, <code>import</code> (админ)\n\
         /qsettings — настройки цитат (админ)\n\n\
         <b>Анекдоты, гифки и стикеры</b>\n\
         /anek | /анек — анекдот с anekdot.ru\n\
         /ia [тема] | /иа [тема] — анекдот от нейросети\n\
         /gif [1-12] — одобренная гифка; /gfi [1-12] — непросмотренная; /gif_off — вкл/выкл гифки (админ); оценка ответом «+» / «-»\n\
         /sfi [1-12] — неоцененный стикер; /sif [1-12] — частый стикер{rule_line}"
    )
}

pub fn dm_commands_text(rule_enabled: bool) -> String {
    let rule_line = if rule_enabled {
        "\n/rule — аудиовыпуск «Говорим по-русски»"
    } else {
        ""
    };
    format!(
        "<b>Команды в личном диалоге 📋</b>\n\n\
         /me — моя глобальная статистика по всем общим чатам\n\
         /top — топ-100 самых используемых вами слов\n\
         /anek | /анек — анекдот с anekdot.ru\n\
         /ia [тема] | /иа [тема] — анекдот от нейросети\n\
         /qsettings — личные настройки цитат{rule_line}\n\n\
         <b>Цитаты в ЛС:</b> просто перешлите одно или несколько сообщений — я склею их в стикер-цитату 💬\n\
         Добавьте меня в группу для статистики, репутации, токсика, тредов /🔥, пула гифок и стикерпака цитат!"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ascii_cyrillic_emoji_and_mentions() {
        assert_eq!(
            parse_command("/анек", "mybot"),
            Some(ParsedCommand {
                kind: BotCommand::Anek,
                args: String::new()
            })
        );
        assert_eq!(
            parse_command("/иа про Rust и кота", "mybot"),
            Some(ParsedCommand {
                kind: BotCommand::AiAnek,
                args: "про Rust и кота".into()
            })
        );
        assert_eq!(
            parse_command("/🔥", "mybot"),
            Some(ParsedCommand {
                kind: BotCommand::HotThreads,
                args: String::new()
            })
        );
        assert_eq!(
            parse_command("/stat@mybot", "mybot"),
            Some(ParsedCommand {
                kind: BotCommand::Stat,
                args: String::new()
            })
        );
        assert_eq!(parse_command("/stat@other_bot", "mybot"), None);
        assert_eq!(
            parse_command("/qpack rename #2 Лучшие перлы", "mybot"),
            Some(ParsedCommand {
                kind: BotCommand::QuotePack,
                args: "rename #2 Лучшие перлы".into()
            })
        );
        assert_eq!(
            parse_command("/qpos 1", "mybot"),
            Some(ParsedCommand {
                kind: BotCommand::QuotePosition,
                args: "1".into()
            })
        );
    }

    #[test]
    fn parses_quote_flags_and_combos() {
        let defaults = QuoteSettings::default_for(1, 2.0);
        let f = parse_quote_flags("-3 rmc p s3.2", &defaults, 10);
        assert_eq!(f.count, -3);
        assert!(f.include_reply);
        assert!(f.include_media);
        assert!(f.smart_crop);
        assert_eq!(f.output_mode, QuoteFlagOutput::PngDocument);
        assert!((f.scale - 3.2).abs() < 0.01);

        let text_story = parse_quote_flags("t s mesh", &defaults, 10);
        assert!(text_story.text_only);
        assert!(!text_story.include_media);
        assert_eq!(text_story.output_mode, QuoteFlagOutput::StoryPhoto);
        assert_eq!(text_story.backdrop, QuoteBackdrop::Mesh);

        let img_classic = parse_quote_flags("i classic", &defaults, 10);
        assert_eq!(img_classic.output_mode, QuoteFlagOutput::BackdropPhoto);
        assert_eq!(img_classic.style, QuoteBubbleStyle::Classic);

        let clamped = parse_quote_flags("99 s99", &defaults, 10);
        assert_eq!(clamped.count, 10);
        assert!((clamped.scale - 4.0).abs() < 0.01);
    }
}
