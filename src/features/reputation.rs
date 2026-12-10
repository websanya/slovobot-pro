use rand::RngExt;

use crate::db::rep::{ChatRepTriggers, RatingEntry, RepChangeOutcome, TriggerEditOp};
use crate::features::text::{escape_html, format_ru_duration_accusative, plural_ru};

/// Match a reply message text against explicit integer deltas (-max..max) or configured +/- words & emojis.
pub fn match_rep_trigger(
    text: &str,
    triggers: &ChatRepTriggers,
    max_delta: i32,
) -> Option<(i32, String)> {
    match_rep_trigger_with(text, triggers, max_delta, || {
        rand::rng().random_range(0..2) == 0
    })
}

fn match_rep_trigger_with(
    text: &str,
    triggers: &ChatRepTriggers,
    max_delta: i32,
    choose_positive: impl FnOnce() -> bool,
) -> Option<(i32, String)> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }

    // 1. Explicit integer delta in [-max_delta ..= +max_delta] excluding 0 (e.g. "+5", "-3", "2")
    if let Ok(val) = trimmed.parse::<i32>()
        && val != 0
        && val.unsigned_abs() <= max_delta.unsigned_abs()
    {
        return Some((val, trimmed.to_owned()));
    }

    let norm = normalize_trigger_word(trimmed);
    let positive = find_trigger(trimmed, &norm, &triggers.pos_emojis, &triggers.pos_words);
    let negative = find_trigger(trimmed, &norm, &triggers.neg_emojis, &triggers.neg_words);
    match (positive, negative) {
        (Some(pos), Some(neg)) => {
            let (delta, trigger) = if choose_positive() {
                (1, pos)
            } else {
                (-1, neg)
            };
            Some((delta, trigger.to_owned()))
        }
        (Some(pos), None) => Some((1, pos.to_owned())),
        (None, Some(neg)) => Some((-1, neg.to_owned())),
        (None, None) => None,
    }
}

fn find_trigger<'a>(
    text: &str,
    normalized: &str,
    emojis: &'a [String],
    words: &'a [String],
) -> Option<&'a str> {
    emojis
        .iter()
        .find(|emoji| emoji.as_str() == text)
        .or_else(|| {
            words
                .iter()
                .find(|word| !normalized.is_empty() && normalize_trigger_word(word) == normalized)
        })
        .map(String::as_str)
}

fn normalize_trigger_word(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed == "+" || trimmed == "-" {
        return trimmed.to_owned();
    }
    trimmed
        .trim_end_matches(['.', '!', '?', ',', ';'])
        .trim()
        .to_lowercase()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RatingCommandsAction {
    Show,
    Edit {
        is_emoji: bool,
        delta: i32,
        op: TriggerEditOp,
        items: Vec<String>,
    },
    Reset {
        delta: Option<i32>,
    },
    InvalidUsage,
}

/// Parse `/rating_commands` arguments matching @Slov0bot syntax:
/// - `/rating_commands`
/// - `/rating_commands +|- set|add|remove слово, другое слово`
/// - `/rating_commands add|set|remove +|- слово, другое слово` (also accepted for convenience!)
/// - `/rating_commands emoji +|- set|add|remove 👍, 🔥`
/// - `/rating_commands reset [+|-]`
pub fn parse_rating_commands_args(args: &str) -> RatingCommandsAction {
    let trimmed = args.trim();
    if trimmed.is_empty() {
        return RatingCommandsAction::Show;
    }

    let mut tokens = trimmed.split_whitespace();
    let Some(first) = tokens.next() else {
        return RatingCommandsAction::Show;
    };

    if first.eq_ignore_ascii_case("reset") {
        let delta = match tokens.next() {
            None => None,
            Some("+") => Some(1),
            Some("-" | "−") => Some(-1),
            Some(_) => return RatingCommandsAction::InvalidUsage,
        };
        return RatingCommandsAction::Reset { delta };
    }

    let (is_emoji, rest_first) = if first.eq_ignore_ascii_case("emoji") {
        let Some(next) = tokens.next() else {
            return RatingCommandsAction::InvalidUsage;
        };
        (true, next)
    } else {
        (false, first)
    };

    let Some(second) = tokens.next() else {
        return RatingCommandsAction::InvalidUsage;
    };

    // Support both `<+|-> <set|add|remove>` and `<set|add|remove> <+|->`
    let (delta, op) = if let (Some(d), Some(o)) = (parse_sign(rest_first), parse_op(second)) {
        (d, o)
    } else if let (Some(o), Some(d)) = (parse_op(rest_first), parse_sign(second)) {
        (d, o)
    } else {
        return RatingCommandsAction::InvalidUsage;
    };

    let remaining: String = tokens.collect::<Vec<_>>().join(" ");
    let items: Vec<String> = remaining
        .split(',')
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();

    if items.is_empty() {
        return RatingCommandsAction::InvalidUsage;
    }

    RatingCommandsAction::Edit {
        is_emoji,
        delta,
        op,
        items,
    }
}

fn parse_sign(s: &str) -> Option<i32> {
    match s {
        "+" => Some(1),
        "-" | "−" => Some(-1),
        _ => None,
    }
}

fn parse_op(s: &str) -> Option<TriggerEditOp> {
    match s.to_lowercase().as_str() {
        "set" => Some(TriggerEditOp::Set),
        "add" => Some(TriggerEditOp::Add),
        "remove" | "del" | "rm" => Some(TriggerEditOp::Remove),
        _ => None,
    }
}

pub fn format_triggers_message(triggers: &ChatRepTriggers, updated_banner: bool) -> String {
    let display = |items: &[String]| {
        if items.is_empty() {
            "нет".to_owned()
        } else {
            items
                .iter()
                .map(|s| escape_html(s))
                .collect::<Vec<_>>()
                .join(", ")
        }
    };
    let prefix = if updated_banner {
        "Настройки рейтинга обновлены.\n\n"
    } else {
        ""
    };
    format!(
        "{prefix}<b>Слова и эмодзи рейтинга</b>\n\n\
         <b>За плюс (+)</b>\n\
         Слова: {}\n\
         Эмодзи: {}\n\n\
         <b>За минус (-)</b>\n\
         Слова: {}\n\
         Эмодзи: {}\n\n\
         <b>Управление (админ)</b>\n\
         Добавить: <code>/rating_commands + add база, топ</code>\n\
         Убрать: <code>/rating_commands - remove кринж</code>\n\
         Заменить список: <code>/rating_commands + set спасибо</code>\n\
         Для эмодзи добавьте <code>emoji</code>: <code>/rating_commands emoji + add 🔥</code>\n\
         Сбросить: <code>/rating_commands reset</code> (или <code>reset +</code> / <code>reset -</code>)",
        display(&triggers.pos_words),
        display(&triggers.pos_emojis),
        display(&triggers.neg_words),
        display(&triggers.neg_emojis),
    )
}

pub fn format_rep_outcome(
    giver_label: &str,
    target_label: &str,
    outcome: &RepChangeOutcome,
) -> Option<String> {
    match outcome {
        RepChangeOutcome::Applied {
            giver_balance,
            target_balance,
            delta,
            self_cost,
            ..
        } => {
            let abs = delta.unsigned_abs() as i64;
            let pts = plural_ru(abs, "очко", "очка", "очков");
            if *delta == 1 {
                Some(format!(
                    "{} ({}) повысил репутацию {} ({})",
                    escape_html(giver_label),
                    giver_balance,
                    escape_html(target_label),
                    target_balance,
                ))
            } else if *delta > 1 {
                Some(format!(
                    "{} ({}) увеличил репутацию {} ({}) на {} {}.",
                    escape_html(giver_label),
                    giver_balance,
                    escape_html(target_label),
                    target_balance,
                    abs,
                    pts,
                ))
            } else if *delta == -1 && *self_cost > 0 {
                Some(format!(
                    "{} ({}) снял с {} ({}) очко репутации, заплатив за это своей репутацией.",
                    escape_html(giver_label),
                    giver_balance,
                    escape_html(target_label),
                    target_balance,
                ))
            } else if *delta == -1 {
                Some(format!(
                    "{} ({}) снял с {} ({}) очко репутации.",
                    escape_html(giver_label),
                    giver_balance,
                    escape_html(target_label),
                    target_balance,
                ))
            } else if *self_cost > 0 {
                Some(format!(
                    "{} ({}) снизил репутацию {} ({}) на {} {}, заплатив за это своей репутацией.",
                    escape_html(giver_label),
                    giver_balance,
                    escape_html(target_label),
                    target_balance,
                    abs,
                    pts,
                ))
            } else {
                Some(format!(
                    "{} ({}) снизил репутацию {} ({}) на {} {}.",
                    escape_html(giver_label),
                    giver_balance,
                    escape_html(target_label),
                    target_balance,
                    abs,
                    pts,
                ))
            }
        }
        RepChangeOutcome::Cooldown { remaining_secs } => Some(format!(
            "Подождите еще {} перед следующим изменением репутации. ⏳",
            format_ru_duration_accusative(*remaining_secs)
        )),
        RepChangeOutcome::InsufficientSelfBalance {
            giver_balance,
            required,
        } => Some(format!(
            "Недостаточно репутации для списания (у вас {}, требуется {}).",
            giver_balance, required
        )),
    }
}

pub fn format_leaderboard(chat_title: &str, entries: &[RatingEntry]) -> String {
    if entries.is_empty() {
        return "Рейтинг пока пуст. Ответьте «+» или числом на любое сообщение в чате.".to_owned();
    }
    let mut out = format!("<b>Рейтинг {}</b>\n\n", escape_html(chat_title));
    for (idx, e) in entries.iter().enumerate() {
        out.push_str(&format!(
            "{}. {} — {}\n",
            idx + 1,
            escape_html(&e.display_name()),
            e.balance
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_triggers() -> ChatRepTriggers {
        ChatRepTriggers {
            pos_words: vec!["+".into(), "база".into(), "мое почтение".into()],
            neg_words: vec!["-".into(), "кринж".into(), "баян".into()],
            pos_emojis: vec!["👍".into(), "🔥".into()],
            neg_emojis: vec!["👎".into(), "🤮".into()],
        }
    }

    #[test]
    fn matches_numbers_words_and_emojis() {
        let t = sample_triggers();
        assert_eq!(match_rep_trigger("+", &t, 10).map(|x| x.0), Some(1));
        assert_eq!(match_rep_trigger("-", &t, 10).map(|x| x.0), Some(-1));
        assert_eq!(match_rep_trigger("5", &t, 10).map(|x| x.0), Some(5));
        assert_eq!(match_rep_trigger("-10", &t, 10).map(|x| x.0), Some(-10));
        assert_eq!(match_rep_trigger("11", &t, 10), None);
        assert_eq!(match_rep_trigger("0", &t, 10), None);
        assert_eq!(match_rep_trigger("База!", &t, 10).map(|x| x.0), Some(1));
        assert_eq!(match_rep_trigger("Кринж.", &t, 10).map(|x| x.0), Some(-1));
        assert_eq!(match_rep_trigger("👍", &t, 10).map(|x| x.0), Some(1));
        assert_eq!(match_rep_trigger("🤮", &t, 10).map(|x| x.0), Some(-1));
    }

    #[test]
    fn matches_either_sign_when_both_are_configured() {
        let mut triggers = sample_triggers();
        triggers.neg_words.push("база".into());
        triggers.neg_emojis.push("👍".into());
        for (text, trigger) in [("База!", "база"), ("👍", "👍")] {
            assert_eq!(
                match_rep_trigger_with(text, &triggers, 10, || true),
                Some((1, trigger.into()))
            );
            assert_eq!(
                match_rep_trigger_with(text, &triggers, 10, || false),
                Some((-1, trigger.into()))
            );
        }
    }

    #[test]
    fn parses_rating_commands_both_orders() {
        assert_eq!(
            parse_rating_commands_args("+ add кайф, годно"),
            RatingCommandsAction::Edit {
                is_emoji: false,
                delta: 1,
                op: TriggerEditOp::Add,
                items: vec!["кайф".into(), "годно".into()],
            }
        );
        assert_eq!(
            parse_rating_commands_args("add - душнила"),
            RatingCommandsAction::Edit {
                is_emoji: false,
                delta: -1,
                op: TriggerEditOp::Add,
                items: vec!["душнила".into()],
            }
        );
        assert_eq!(
            parse_rating_commands_args("emoji + set 👍, 🔥"),
            RatingCommandsAction::Edit {
                is_emoji: true,
                delta: 1,
                op: TriggerEditOp::Set,
                items: vec!["👍".into(), "🔥".into()],
            }
        );
        assert_eq!(
            parse_rating_commands_args("reset -"),
            RatingCommandsAction::Reset { delta: Some(-1) }
        );
    }

    #[test]
    fn formats_triggers_message_with_escaped_html() {
        let mut t = sample_triggers();
        t.pos_words.push("<ток> & ок".into());
        t.neg_emojis.clear();
        let html = format_triggers_message(&t, true);
        assert!(html.starts_with("Настройки рейтинга обновлены."));
        assert!(html.contains("&lt;ток&gt; &amp; ок"));
        assert!(html.contains("Эмодзи: нет"));
        assert!(html.contains("<code>/rating_commands + add база, топ</code>"));
    }
}
