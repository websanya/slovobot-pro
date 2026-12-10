use rand::RngExt;

use crate::config::ToxicConfig;
use crate::db::toxic::{PassiveToxicOutcome, ToxicNominationOutcome};
use crate::features::text::{escape_html, format_number, format_ru_duration_accusative};

const KNOCKOFF_FLAVORS: &[&str] = &[
    "метким выстрелом сбил корону токсичности с головы",
    "сбил мощной струей воды корону токсичности с головы",
    "дружески снял и выбросил корону токсичности с головы",
    "осторожно сбросил палочкой корону токсичности с головы",
    "незаметно сбросил корону токсичности с головы",
];

const TOXIC_EMOJIS: &[&str] = &["👎", "🤮", "🙊", "😡"];

pub fn is_toxic_reply_trigger(text: &str) -> bool {
    let norm = text
        .trim()
        .trim_end_matches(['.', '!', '?'])
        .trim()
        .to_lowercase();
    norm == "токсик"
}

pub fn format_nomination_outcome(
    actor_mention: &str,
    target_mention: &str,
    prev_toxic_mention: Option<&str>,
    outcome: &ToxicNominationOutcome,
) -> String {
    let mut rng = rand::rng();
    let emoji = TOXIC_EMOJIS[rng.random_range(0..TOXIC_EMOJIS.len())];

    match outcome {
        ToxicNominationOutcome::ActorIsAlreadyToxic => {
            "Токсик не может выбрать другого токсика.".to_owned()
        }
        ToxicNominationOutcome::TargetIsAlreadyToxic { .. } => {
            format!(
                "Пользователь {} уже токсик. 👀",
                escape_html(target_mention)
            )
        }
        ToxicNominationOutcome::Cooldown { remaining_secs } => {
            format!(
                "Подождите еще {} перед следующей попыткой назначить токсика. ⏳",
                format_ru_duration_accusative(*remaining_secs)
            )
        }
        ToxicNominationOutcome::SelfNominated { .. } => {
            format!(
                "Пользователь {} передал титул токсика самому себе. 🙊\n#toxic",
                escape_html(actor_mention)
            )
        }
        ToxicNominationOutcome::Backfired { .. } => {
            format!(
                "В попытке назначить нового токсика, {} сам стал токсиком.\n#toxic",
                escape_html(actor_mention)
            )
        }
        ToxicNominationOutcome::Assigned { .. } => {
            format!(
                "Пользователь {} передал титул токсика → {}. {}\n#toxic",
                escape_html(actor_mention),
                escape_html(target_mention),
                emoji
            )
        }
        ToxicNominationOutcome::Stolen { .. } => {
            let prev = prev_toxic_mention.unwrap_or("прошлого токсика");
            format!(
                "Пользователь {} снял с головы {} титул токсика и передал его → {}. {}\n#toxic",
                escape_html(actor_mention),
                escape_html(prev),
                escape_html(target_mention),
                emoji
            )
        }
    }
}

pub fn format_passive_outcome(
    actor_mention: &str,
    prev_toxic_mention: &str,
    outcome: &PassiveToxicOutcome,
    cfg: &ToxicConfig,
) -> Option<String> {
    match outcome {
        PassiveToxicOutcome::None => None,
        PassiveToxicOutcome::KnockedOff { .. } => {
            let mut rng = rand::rng();
            let flavor = KNOCKOFF_FLAVORS[rng.random_range(0..KNOCKOFF_FLAVORS.len())];
            let one_in = if cfg.knockoff_bps > 0 {
                (10_000.0 / f64::from(cfg.knockoff_bps)).round() as u32
            } else {
                0
            };
            Some(format!(
                "Пользователь {} {} {} 👑\n\
                 Токсика больше нет.\n\
                 Шанс сбросить корону: {} (1:{}). {} повезло.\n\
                 #toxic",
                escape_html(actor_mention),
                flavor,
                escape_html(prev_toxic_mention),
                format_bps_percent(cfg.knockoff_bps),
                format_number(i64::from(one_in)),
                escape_html(actor_mention),
            ))
        }
        PassiveToxicOutcome::Contagion { .. } => Some(format!(
            "Пользователь {} испачкался об токсика {} и забрал его титул себе. 🦠\n#toxic",
            escape_html(actor_mention),
            escape_html(prev_toxic_mention),
        )),
    }
}

fn format_bps_percent(bps: u16) -> String {
    if bps.is_multiple_of(100) {
        format!("{}%", bps / 100)
    } else if bps.is_multiple_of(10) {
        format!("{},{}%", bps / 100, (bps % 100) / 10)
    } else {
        format!("{},{:02}%", bps / 100, bps % 100)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_toxic_plain_text_triggers() {
        assert!(is_toxic_reply_trigger("Токсик"));
        assert!(is_toxic_reply_trigger("Токсик."));
        assert!(is_toxic_reply_trigger("  токсик! "));
        assert!(!is_toxic_reply_trigger("ты токсик сегодня"));
    }

    #[test]
    fn formats_knockoff_probability_in_russian_percent() {
        assert_eq!(format_bps_percent(0), "0%");
        assert_eq!(format_bps_percent(100), "1%");
        assert_eq!(format_bps_percent(50), "0,5%");
        assert_eq!(format_bps_percent(25), "0,25%");
        assert_eq!(format_bps_percent(150), "1,5%");
    }
}
