//! Каталог достижений, агрегация дневной активности и рендеринг объявлений.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

use crate::features::text::escape_html;

pub const CATALOG_VERSION: &str = "v1.13.0-mvp20";
pub const ACTIVE_DAY_MIN_MSGS: i64 = 3;
pub const DAILY_MSG_CAP: i64 = 40;
pub const COMEBACK_PAUSE_DAYS: i64 = 30;
pub const COMEBACK_PRIOR_ACTIVE_DAYS: i32 = 7;
pub const COMEBACK_POST_ACTIVE_DAYS: i16 = 3;
pub const CLEAN_SPEECH_STREAK_DAYS: usize = 14;
pub const CLEAN_SPEECH_MIN_DAILY_MSGS: i32 = 5;
pub const QUIZ_STREAK_DAYS: usize = 5;
pub const MAX_SUMMARY_ITEMS: usize = 5;
pub const SUMMARY_WINDOW_HOURS: i64 = 36;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AchievementGroup {
    Stats,
    Quotes,
    Daily,
    Reputation,
    Challenges,
    MiniApp,
}

impl AchievementGroup {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Stats => "stats",
            Self::Quotes => "quotes",
            Self::Daily => "daily",
            Self::Reputation => "reputation",
            Self::Challenges => "challenges",
            Self::MiniApp => "mini_app",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Stats => "Статистика",
            Self::Quotes => "Цитаты",
            Self::Daily => "Игры дня",
            Self::Reputation => "Репутация",
            Self::Challenges => "Челленджи",
            Self::MiniApp => "Mini App",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AchievementRarity {
    Common,
    Rare,
    Epic,
    Legendary,
}

impl AchievementRarity {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Common => "common",
            Self::Rare => "rare",
            Self::Epic => "epic",
            Self::Legendary => "legendary",
        }
    }

    pub fn emoji(&self) -> &'static str {
        match self {
            Self::Common => "🥉",
            Self::Rare => "🥈",
            Self::Epic => "🥇",
            Self::Legendary => "👑",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Common => "Обычная",
            Self::Rare => "Редкая",
            Self::Epic => "Эпическая",
            Self::Legendary => "Легендарная",
        }
    }

    pub fn is_summary_eligible(&self) -> bool {
        !matches!(self, Self::Common)
    }

    pub fn is_rare_post_eligible(&self) -> bool {
        matches!(self, Self::Epic | Self::Legendary)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AchievementDelivery {
    Off,
    Summary,
    Rare,
    AllEphemeral,
}

impl AchievementDelivery {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Summary => "summary",
            Self::Rare => "rare",
            Self::AllEphemeral => "all_ephemeral",
        }
    }

    pub fn parse_db(s: &str) -> Self {
        match s {
            "off" => Self::Off,
            "summary" => Self::Summary,
            "rare" => Self::Rare,
            "all_ephemeral" => Self::AllEphemeral,
            _ => Self::Summary,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Off => "Выключены",
            Self::Summary => "В итогах дня (21:55)",
            Self::Rare => "Пост для эпик/лег.",
            Self::AllEphemeral => "Эфемерно (позже)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AchievementTier {
    pub level: i16,
    pub threshold: i64,
    pub secondary_threshold: Option<i64>,
    pub rarity: AchievementRarity,
    pub description: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AchievementDef {
    pub id: &'static str,
    pub group: AchievementGroup,
    pub emoji: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub is_secret: bool,
    pub tiers: &'static [AchievementTier],
}

pub const ACHIEVEMENTS: &[AchievementDef] = &[
    AchievementDef {
        id: "stats_regular",
        group: AchievementGroup::Stats,
        emoji: "🏠",
        title: "Свой в чате",
        description: "Регулярная активность в чате",
        is_secret: false,
        tiers: &[
            AchievementTier {
                level: 1,
                threshold: 7,
                secondary_threshold: None,
                rarity: AchievementRarity::Common,
                description: "Был в чате 7 разных дней",
            },
            AchievementTier {
                level: 2,
                threshold: 30,
                secondary_threshold: None,
                rarity: AchievementRarity::Rare,
                description: "Был в чате 30 разных дней",
            },
            AchievementTier {
                level: 3,
                threshold: 100,
                secondary_threshold: None,
                rarity: AchievementRarity::Epic,
                description: "Был в чате 100 разных дней",
            },
        ],
    },
    AchievementDef {
        id: "stats_voice",
        group: AchievementGroup::Stats,
        emoji: "💬",
        title: "Голос чата",
        description: "Сообщений написано (с дневным потолком)",
        is_secret: false,
        tiers: &[
            AchievementTier {
                level: 1,
                threshold: 500,
                secondary_threshold: None,
                rarity: AchievementRarity::Common,
                description: "500 сообщений с учетом дневного лимита",
            },
            AchievementTier {
                level: 2,
                threshold: 2500,
                secondary_threshold: None,
                rarity: AchievementRarity::Rare,
                description: "2500 сообщений с учетом дневного лимита",
            },
            AchievementTier {
                level: 3,
                threshold: 10000,
                secondary_threshold: None,
                rarity: AchievementRarity::Epic,
                description: "10000 сообщений с учетом дневного лимита",
            },
        ],
    },
    AchievementDef {
        id: "stats_erudite",
        group: AchievementGroup::Stats,
        emoji: "📚",
        title: "Эрудит",
        description: "Разнообразие словаря и активность",
        is_secret: false,
        tiers: &[
            AchievementTier {
                level: 1,
                threshold: 2000,
                secondary_threshold: Some(30),
                rarity: AchievementRarity::Rare,
                description: "2000 разных слов и 30 активных дней",
            },
            AchievementTier {
                level: 2,
                threshold: 7000,
                secondary_threshold: Some(90),
                rarity: AchievementRarity::Epic,
                description: "7000 разных слов и 90 активных дней",
            },
        ],
    },
    AchievementDef {
        id: "stats_multiformat",
        group: AchievementGroup::Stats,
        emoji: "🎨",
        title: "Мультиформатник",
        description: "Отправил все 6 типов медиа",
        is_secret: false,
        tiers: &[AchievementTier {
            level: 1,
            threshold: 6,
            secondary_threshold: None,
            rarity: AchievementRarity::Common,
            description: "Фото, видео, голосовые, видеокружки, стикеры и гиф",
        }],
    },
    AchievementDef {
        id: "stats_veteran",
        group: AchievementGroup::Stats,
        emoji: "🕰",
        title: "Старожил",
        description: "Давность первого сообщения и активность",
        is_secret: false,
        tiers: &[
            AchievementTier {
                level: 1,
                threshold: 180,
                secondary_threshold: Some(30),
                rarity: AchievementRarity::Rare,
                description: "Первое сообщение 180 дней назад и 30 активных дней",
            },
            AchievementTier {
                level: 2,
                threshold: 365,
                secondary_threshold: Some(60),
                rarity: AchievementRarity::Legendary,
                description: "Первое сообщение 365 дней назад и 60 активных дней",
            },
        ],
    },
    AchievementDef {
        id: "stats_comeback",
        group: AchievementGroup::Stats,
        emoji: "🪃",
        title: "Возвращение",
        description: "Возврат после длительной паузы",
        is_secret: true,
        tiers: &[AchievementTier {
            level: 1,
            threshold: 3,
            secondary_threshold: None,
            rarity: AchievementRarity::Rare,
            description: "Пауза от 30 дней: 7 активных дней до и 3 после",
        }],
    },
    AchievementDef {
        id: "quotes_first_find",
        group: AchievementGroup::Quotes,
        emoji: "🔖",
        title: "Первая находка",
        description: "Первая сохраненная чужая цитата",
        is_secret: false,
        tiers: &[AchievementTier {
            level: 1,
            threshold: 1,
            secondary_threshold: None,
            rarity: AchievementRarity::Common,
            description: "Сохранил одну чужую цитату в пак чата",
        }],
    },
    AchievementDef {
        id: "quotes_curator",
        group: AchievementGroup::Quotes,
        emoji: "🗂",
        title: "Куратор фонда",
        description: "Коллекция сохраненных цитат",
        is_secret: false,
        tiers: &[
            AchievementTier {
                level: 1,
                threshold: 10,
                secondary_threshold: Some(5),
                rarity: AchievementRarity::Rare,
                description: "10 чужих цитат от 5 разных авторов в 5 разных дней",
            },
            AchievementTier {
                level: 2,
                threshold: 30,
                secondary_threshold: Some(10),
                rarity: AchievementRarity::Epic,
                description: "30 чужих цитат от 10 разных авторов в 15 разных дней",
            },
        ],
    },
    AchievementDef {
        id: "quotes_in_fund",
        group: AchievementGroup::Quotes,
        emoji: "📜",
        title: "Попал в фонд",
        description: "Твоя фраза сохранена другим",
        is_secret: false,
        tiers: &[AchievementTier {
            level: 1,
            threshold: 1,
            secondary_threshold: None,
            rarity: AchievementRarity::Common,
            description: "Твоя фраза сохранена другим участником",
        }],
    },
    AchievementDef {
        id: "quotes_golden_voice",
        group: AchievementGroup::Quotes,
        emoji: "✨",
        title: "Золотой голос",
        description: "Твои фразы цитируют другие",
        is_secret: false,
        tiers: &[AchievementTier {
            level: 1,
            threshold: 10,
            secondary_threshold: Some(3),
            rarity: AchievementRarity::Epic,
            description: "10 твоих фраз сохранили 3 разных человека",
        }],
    },
    AchievementDef {
        id: "daily_winner",
        group: AchievementGroup::Daily,
        emoji: "🎲",
        title: "Победитель дня",
        description: "Победа в игре дня",
        is_secret: false,
        tiers: &[AchievementTier {
            level: 1,
            threshold: 1,
            secondary_threshold: None,
            rarity: AchievementRarity::Common,
            description: "Первая победа в игре дня",
        }],
    },
    AchievementDef {
        id: "daily_combo",
        group: AchievementGroup::Daily,
        emoji: "⚡",
        title: "Комбо",
        description: "Обе игры в один день",
        is_secret: false,
        tiers: &[AchievementTier {
            level: 1,
            threshold: 1,
            secondary_threshold: None,
            rarity: AchievementRarity::Rare,
            description: "Победа в обеих играх дня в один день",
        }],
    },
    AchievementDef {
        id: "rep_first_plus",
        group: AchievementGroup::Reputation,
        emoji: "➕",
        title: "Первый плюс",
        description: "Первая положительная реакция",
        is_secret: false,
        tiers: &[AchievementTier {
            level: 1,
            threshold: 1,
            secondary_threshold: None,
            rarity: AchievementRarity::Common,
            description: "Первая положительная реакция в чате",
        }],
    },
    AchievementDef {
        id: "rep_kind_giver",
        group: AchievementGroup::Reputation,
        emoji: "🤝",
        title: "Раздающий добро",
        description: "Положительные реакции разным людям",
        is_secret: false,
        tiers: &[
            AchievementTier {
                level: 1,
                threshold: 10,
                secondary_threshold: Some(5),
                rarity: AchievementRarity::Rare,
                description: "Плюсы 10 разным людям в 5 разных дней",
            },
            AchievementTier {
                level: 2,
                threshold: 25,
                secondary_threshold: Some(15),
                rarity: AchievementRarity::Epic,
                description: "Плюсы 25 разным людям в 15 разных дней",
            },
        ],
    },
    AchievementDef {
        id: "rep_favorite",
        group: AchievementGroup::Reputation,
        emoji: "🌟",
        title: "Любимчик чата",
        description: "Плюсы от активных участников",
        is_secret: false,
        tiers: &[
            AchievementTier {
                level: 1,
                threshold: 10,
                secondary_threshold: None,
                rarity: AchievementRarity::Rare,
                description: "Плюсы от 10 активных людей чата (7 и более дней)",
            },
            AchievementTier {
                level: 2,
                threshold: 25,
                secondary_threshold: None,
                rarity: AchievementRarity::Epic,
                description: "Плюсы от 25 активных людей чата (7 и более дней)",
            },
        ],
    },
    AchievementDef {
        id: "nofuck_streak",
        group: AchievementGroup::Challenges,
        emoji: "🛡",
        title: "Без мата",
        description: "Серия без мата с живой активностью",
        is_secret: false,
        tiers: &[
            AchievementTier {
                level: 1,
                threshold: 24,
                secondary_threshold: Some(20),
                rarity: AchievementRarity::Rare,
                description: "24 часа без мата и 20 сообщений",
            },
            AchievementTier {
                level: 2,
                threshold: 168,
                secondary_threshold: Some(100),
                rarity: AchievementRarity::Legendary,
                description: "168 часов без мата и 100 сообщений",
            },
        ],
    },
    AchievementDef {
        id: "clean_speech",
        group: AchievementGroup::Challenges,
        emoji: "🧼",
        title: "Чистая речь",
        description: "Длинная чистая серия",
        is_secret: true,
        tiers: &[AchievementTier {
            level: 1,
            threshold: 14,
            secondary_threshold: None,
            rarity: AchievementRarity::Epic,
            description: "14 активных дней подряд: от 5 сообщений и 0 мата",
        }],
    },
    AchievementDef {
        id: "quiz_first_run",
        group: AchievementGroup::MiniApp,
        emoji: "🎮",
        title: "Первый прогон",
        description: "Первый завершенный прогон викторины",
        is_secret: false,
        tiers: &[AchievementTier {
            level: 1,
            threshold: 1,
            secondary_threshold: None,
            rarity: AchievementRarity::Common,
            description: "Первый завершенный прогон викторины",
        }],
    },
    AchievementDef {
        id: "quiz_perfect_daily",
        group: AchievementGroup::MiniApp,
        emoji: "🎯",
        title: "Идеальный раунд",
        description: "Идеальный ежедневный раунд",
        is_secret: false,
        tiers: &[AchievementTier {
            level: 1,
            threshold: 1,
            secondary_threshold: None,
            rarity: AchievementRarity::Rare,
            description: "Ежедневный раунд от 5 вопросов со 100% верных ответов",
        }],
    },
    AchievementDef {
        id: "quiz_five_days",
        group: AchievementGroup::MiniApp,
        emoji: "🔥",
        title: "Пять дней подряд",
        description: "Серия дней в викторине дня",
        is_secret: false,
        tiers: &[AchievementTier {
            level: 1,
            threshold: 5,
            secondary_threshold: None,
            rarity: AchievementRarity::Epic,
            description: "5 дней подряд в ежедневной викторине",
        }],
    },
];

pub fn find_achievement(id: &str) -> Option<&'static AchievementDef> {
    ACHIEVEMENTS.iter().find(|def| def.id == id)
}

pub fn find_tier(
    id: &str,
    level: i16,
) -> Option<(&'static AchievementDef, &'static AchievementTier)> {
    let def = find_achievement(id)?;
    let tier = def.tiers.iter().find(|tier| tier.level == level)?;
    Some((def, tier))
}

pub fn level_roman(level: i16) -> &'static str {
    match level {
        1 => "I",
        2 => "II",
        3 => "III",
        _ => "I",
    }
}

pub fn is_system_or_bot_user(user_id: i64, is_bot: bool) -> bool {
    user_id <= 0 || is_bot || matches!(user_id, 777_000 | 1_087_968_824 | 136_817_688)
}

#[derive(Debug, Clone, Default)]
pub struct ActivityProgressState {
    pub first_msg_at: Option<DateTime<Utc>>,
    pub synced_through_day: Option<NaiveDate>,
    pub last_active_day: Option<NaiveDate>,
    pub active_days_total: i32,
    pub capped_msg_total: i32,
    pub comeback_post_pause_days: i16,
}

pub fn fold_daily_activity(
    state: &mut ActivityProgressState,
    day: NaiveDate,
    msg_count: i64,
    first_msg_of_day: Option<DateTime<Utc>>,
) {
    if let Some(synced) = state.synced_through_day
        && day <= synced
    {
        return;
    }

    if let Some(ts) = first_msg_of_day {
        state.first_msg_at = Some(match state.first_msg_at {
            Some(cur) if cur <= ts => cur,
            _ => ts,
        });
    }

    state.capped_msg_total = state
        .capped_msg_total
        .saturating_add(msg_count.clamp(0, DAILY_MSG_CAP) as i32);

    if msg_count >= ACTIVE_DAY_MIN_MSGS {
        if let Some(last) = state.last_active_day {
            if (day - last).num_days() >= COMEBACK_PAUSE_DAYS
                && state.active_days_total >= COMEBACK_PRIOR_ACTIVE_DAYS
            {
                state.comeback_post_pause_days = 1;
            } else if state.comeback_post_pause_days > 0 {
                state.comeback_post_pause_days = state.comeback_post_pause_days.saturating_add(1);
            }
        }
        state.active_days_total = state.active_days_total.saturating_add(1);
        state.last_active_day = Some(day);
    }

    state.synced_through_day = Some(day);
}

pub fn overlay_today_activity(
    base: &ActivityProgressState,
    today: NaiveDate,
    today_msg_count: i64,
    today_first_msg: Option<DateTime<Utc>>,
) -> ActivityProgressState {
    let mut next = base.clone();
    fold_daily_activity(&mut next, today, today_msg_count, today_first_msg);
    next
}

pub fn max_clean_speech_streak(days_desc_or_unsorted: &[(NaiveDate, i32, i32)]) -> i32 {
    let mut days: Vec<NaiveDate> = days_desc_or_unsorted
        .iter()
        .filter(|(_, msg_count, swear_count)| {
            *msg_count >= CLEAN_SPEECH_MIN_DAILY_MSGS && *swear_count == 0
        })
        .map(|(day, _, _)| *day)
        .collect();
    days.sort_unstable();
    days.dedup();

    let mut best: i32 = 0;
    let mut streak: i32 = 0;
    let mut prev: Option<NaiveDate> = None;
    for day in days {
        streak = match prev {
            Some(p) if (day - p).num_days() == 1 => streak + 1,
            _ => 1,
        };
        best = best.max(streak);
        prev = Some(day);
    }
    best
}

pub fn max_consecutive_dates(dates: &[NaiveDate]) -> i32 {
    let mut uniq: HashSet<NaiveDate> = HashSet::with_capacity(dates.len());
    for day in dates {
        uniq.insert(*day);
    }
    let mut days: Vec<NaiveDate> = uniq.into_iter().collect();
    days.sort_unstable();

    let mut best: i32 = 0;
    let mut streak: i32 = 0;
    let mut prev: Option<NaiveDate> = None;
    for day in days {
        streak = match prev {
            Some(p) if (day - p).num_days() == 1 => streak + 1,
            _ => 1,
        };
        best = best.max(streak);
        prev = Some(day);
    }
    best
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(PartialEq, Eq))]
pub struct UnlockedBadgeSummary {
    pub achievement_id: String,
    pub level: i16,
    pub rarity: AchievementRarity,
    pub unlocked_at: DateTime<Utc>,
    pub backfilled: bool,
}

pub fn select_top_rare_badges(
    unlocked: &[UnlockedBadgeSummary],
    limit: usize,
) -> Vec<UnlockedBadgeSummary> {
    let mut best: HashMap<&str, &UnlockedBadgeSummary> = HashMap::new();
    for badge in unlocked {
        match best.get(badge.achievement_id.as_str()) {
            Some(cur) if cur.level >= badge.level => {}
            _ => {
                best.insert(badge.achievement_id.as_str(), badge);
            }
        }
    }

    let mut out: Vec<UnlockedBadgeSummary> = best.into_values().cloned().collect();
    out.sort_by(|a, b| {
        b.rarity
            .cmp(&a.rarity)
            .then_with(|| b.unlocked_at.cmp(&a.unlocked_at))
            .then_with(|| a.achievement_id.cmp(&b.achievement_id))
    });
    out.truncate(limit);
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(PartialEq, Eq))]
pub struct PendingAnnouncement {
    pub user_id: i64,
    pub display_name: String,
    pub achievement_id: String,
    pub level: i16,
    pub rarity: AchievementRarity,
    pub is_secret: bool,
}

fn level_suffix(def: &AchievementDef, level: i16) -> String {
    if def.tiers.len() > 1 {
        format!(" {}", level_roman(level))
    } else {
        String::new()
    }
}

pub fn render_summary_block(items: &[PendingAnnouncement]) -> Option<String> {
    let mut eligible: Vec<&PendingAnnouncement> = items
        .iter()
        .filter(|item| item.rarity.is_summary_eligible())
        .collect();
    eligible.sort_by_key(|a| std::cmp::Reverse(a.rarity));
    eligible.truncate(MAX_SUMMARY_ITEMS);
    if eligible.is_empty() {
        return None;
    }

    let mut lines: Vec<String> = vec!["🏆 <b>Достижения дня</b>".to_string()];
    for item in eligible {
        let name = escape_html(&item.display_name);
        if item.is_secret {
            lines.push(format!(
                "• {}: {} секретное достижение",
                name,
                item.rarity.emoji()
            ));
        } else if let Some(def) = find_achievement(&item.achievement_id) {
            lines.push(format!(
                "• {}: {} <b>{}</b>{} ({})",
                name,
                def.emoji,
                def.title,
                level_suffix(def, item.level),
                item.rarity.label()
            ));
        } else {
            lines.push(format!("• {}: {} достижение", name, item.rarity.emoji()));
        }
    }
    lines.push("Все достижения: /me".to_string());
    Some(lines.join("\n"))
}

pub fn render_rare_post(item: &PendingAnnouncement) -> Option<String> {
    if !item.rarity.is_rare_post_eligible() {
        return None;
    }
    let name = escape_html(&item.display_name);
    let line = if item.is_secret {
        format!(
            "{} {} секретное достижение ({})",
            item.rarity.emoji(),
            name,
            item.rarity.label()
        )
    } else if let Some(def) = find_achievement(&item.achievement_id) {
        format!(
            "{} {} {} <b>{}</b>{} ({})",
            item.rarity.emoji(),
            name,
            def.emoji,
            def.title,
            level_suffix(def, item.level),
            item.rarity.label()
        )
    } else {
        format!(
            "{} {} достижение ({})",
            item.rarity.emoji(),
            name,
            item.rarity.label()
        )
    };
    Some(format!("{}\nВсе достижения: /me", line))
}

pub fn render_me_achievements_line(
    unlocked_unique_count: usize,
    total_catalog: usize,
    badges: &[UnlockedBadgeSummary],
) -> String {
    let head = format!("🏆 Достижения: {}/{}", unlocked_unique_count, total_catalog);
    if badges.is_empty() {
        return head;
    }
    let mut parts: Vec<String> = Vec::new();
    for badge in badges.iter().take(3) {
        if let Some(def) = find_achievement(&badge.achievement_id) {
            parts.push(format!(
                "{} {}{}",
                badge.rarity.emoji(),
                def.title,
                level_suffix(def, badge.level)
            ));
        } else {
            parts.push(badge.rarity.emoji().to_string());
        }
    }
    format!("{} · {}", head, parts.join(", "))
}

pub fn render_me_achievements_list(
    unlocked: &[UnlockedBadgeSummary],
    total_catalog: usize,
) -> String {
    let mut best: HashMap<&str, &UnlockedBadgeSummary> = HashMap::new();
    for badge in unlocked {
        match best.get(badge.achievement_id.as_str()) {
            Some(cur) if cur.level >= badge.level => {}
            _ => {
                best.insert(badge.achievement_id.as_str(), badge);
            }
        }
    }

    let unique_count = best.len();
    let mut rows: Vec<&&UnlockedBadgeSummary> = best.values().collect();
    rows.sort_by(|a, b| {
        b.rarity
            .cmp(&a.rarity)
            .then_with(|| a.achievement_id.cmp(&b.achievement_id))
    });

    let mut lines: Vec<String> = vec![format!(
        "🏆 <b>Достижения: {}/{}</b>",
        unique_count, total_catalog
    )];
    if rows.is_empty() {
        lines.push("Пока нет открытых достижений.".to_string());
    }
    for badge in rows {
        if let Some(def) = find_achievement(&badge.achievement_id) {
            let backfill = if badge.backfilled {
                " <i>(получено до v1.13)</i>"
            } else {
                ""
            };
            lines.push(format!(
                "• {} <b>{}</b>{}{}",
                def.emoji,
                def.title,
                level_suffix(def, badge.level),
                backfill
            ));
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn ym(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    fn ts(secs: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(secs, 0).unwrap()
    }

    fn badge(
        id: &str,
        level: i16,
        rarity: AchievementRarity,
        backfilled: bool,
        secs: i64,
    ) -> UnlockedBadgeSummary {
        UnlockedBadgeSummary {
            achievement_id: id.to_string(),
            level,
            rarity,
            unlocked_at: ts(secs),
            backfilled,
        }
    }

    fn pending(
        id: &str,
        level: i16,
        rarity: AchievementRarity,
        name: &str,
        secret: bool,
    ) -> PendingAnnouncement {
        PendingAnnouncement {
            user_id: 42,
            display_name: name.to_string(),
            achievement_id: id.to_string(),
            level,
            rarity,
            is_secret: secret,
        }
    }

    #[test]
    fn catalog_has_exactly_20_unique_ids() {
        assert_eq!(ACHIEVEMENTS.len(), 20);
        let mut seen: HashSet<&str> = HashSet::new();
        for def in ACHIEVEMENTS {
            assert!(seen.insert(def.id), "duplicate id: {}", def.id);
            assert!(!def.tiers.is_empty(), "empty tiers: {}", def.id);
            for (idx, tier) in def.tiers.iter().enumerate() {
                assert_eq!(tier.level, idx as i16 + 1, "bad levels: {}", def.id);
            }
        }
        assert_eq!(seen.len(), 20);
    }

    #[test]
    fn typography_is_clean_across_catalog() {
        fn check(s: &str) {
            assert!(!s.contains('ё'), "found ё in {:?}", s);
            assert!(!s.contains('Ё'), "found Ё in {:?}", s);
            assert!(!s.contains('—'), "found em dash in {:?}", s);
            assert!(!s.contains("--"), "found -- in {:?}", s);
            assert!(!s.contains('\u{202F}'), "found U+202F in {:?}", s);
        }
        for def in ACHIEVEMENTS {
            check(def.id);
            check(def.title);
            check(def.description);
            for tier in def.tiers {
                check(tier.description);
            }
        }
        for group in [
            AchievementGroup::Stats,
            AchievementGroup::Quotes,
            AchievementGroup::Daily,
            AchievementGroup::Reputation,
            AchievementGroup::Challenges,
            AchievementGroup::MiniApp,
        ] {
            check(group.as_str());
            check(group.label());
        }
        for rarity in [
            AchievementRarity::Common,
            AchievementRarity::Rare,
            AchievementRarity::Epic,
            AchievementRarity::Legendary,
        ] {
            check(rarity.as_str());
            check(rarity.label());
        }
        for delivery in [
            AchievementDelivery::Off,
            AchievementDelivery::Summary,
            AchievementDelivery::Rare,
            AchievementDelivery::AllEphemeral,
        ] {
            check(delivery.as_str());
            check(delivery.label());
        }
    }

    #[test]
    fn fold_daily_activity_caps_counts_and_comeback() {
        let mut state = ActivityProgressState::default();
        let d1 = ym(2024, 1, 1);

        // Потолок: 100 сообщений за день засчитываются только как 40.
        fold_daily_activity(&mut state, d1, 100, None);
        assert_eq!(state.capped_msg_total, 40);
        assert_eq!(state.active_days_total, 1);
        assert_eq!(state.last_active_day, Some(d1));

        // Повторный fold за уже синхронизированный день игнорируется.
        fold_daily_activity(&mut state, d1, 100, None);
        assert_eq!(state.capped_msg_total, 40);

        // День ниже минимума: сообщения считаются, активным днем не становится.
        let d2 = ym(2024, 1, 2);
        fold_daily_activity(&mut state, d2, 2, None);
        assert_eq!(state.capped_msg_total, 42);
        assert_eq!(state.active_days_total, 1);
        assert_eq!(state.last_active_day, Some(d1));

        // first_msg_at хранит минимум.
        let t_late = ts(1_704_153_600);
        let t_early = ts(1_704_067_200);
        fold_daily_activity(&mut state, ym(2024, 1, 3), 3, Some(t_late));
        assert_eq!(state.first_msg_at, Some(t_late));
        fold_daily_activity(&mut state, ym(2024, 1, 4), 3, Some(t_early));
        assert_eq!(state.first_msg_at, Some(t_early));

        // Добираем 7 активных дней и уходим в паузу 30+ дней -> comeback.
        let mut state2 = ActivityProgressState::default();
        for day in 1..=7 {
            fold_daily_activity(&mut state2, ym(2024, 2, day), 5, None);
        }
        assert_eq!(state2.active_days_total, 7);
        assert_eq!(state2.comeback_post_pause_days, 0);
        fold_daily_activity(&mut state2, ym(2024, 2, 8), 2, None);
        assert_eq!(state2.last_active_day, Some(ym(2024, 2, 7)));
        fold_daily_activity(&mut state2, ym(2024, 3, 20), 5, None);
        assert_eq!(state2.comeback_post_pause_days, 1);
        assert_eq!(state2.active_days_total, 8);
        fold_daily_activity(&mut state2, ym(2024, 3, 21), 5, None);
        assert_eq!(state2.comeback_post_pause_days, 2);
    }

    #[test]
    fn overlay_today_activity_does_not_mutate_base() {
        let mut base = ActivityProgressState::default();
        fold_daily_activity(&mut base, ym(2024, 1, 1), 5, None);
        let base_synced = base.synced_through_day;
        let base_capped = base.capped_msg_total;
        let base_active = base.active_days_total;

        let today = ym(2024, 1, 2);
        let out = overlay_today_activity(&base, today, 10, None);
        assert_eq!(base.synced_through_day, base_synced);
        assert_eq!(base.capped_msg_total, base_capped);
        assert_eq!(base.active_days_total, base_active);
        assert_eq!(base.last_active_day, Some(ym(2024, 1, 1)));

        assert_eq!(out.capped_msg_total, base_capped + 10);
        assert_eq!(out.active_days_total, base_active + 1);
        assert_eq!(out.synced_through_day, Some(today));
    }

    #[test]
    fn max_clean_speech_streak_breaks_on_gap_and_swear() {
        let gap_days = vec![
            (ym(2024, 1, 1), 5, 0),
            (ym(2024, 1, 2), 7, 0),
            (ym(2024, 1, 5), 6, 0),
        ];
        assert_eq!(max_clean_speech_streak(&gap_days), 2);

        let swear_days = vec![
            (ym(2024, 1, 1), 5, 0),
            (ym(2024, 1, 2), 7, 0),
            (ym(2024, 1, 3), 6, 0),
            (ym(2024, 1, 4), 6, 2),
            (ym(2024, 1, 5), 5, 0),
            (ym(2024, 1, 6), 5, 0),
        ];
        assert_eq!(max_clean_speech_streak(&swear_days), 3);

        let low_msg_days = vec![
            (ym(2024, 1, 1), 5, 0),
            (ym(2024, 1, 2), 3, 0),
            (ym(2024, 1, 3), 5, 0),
        ];
        assert_eq!(max_clean_speech_streak(&low_msg_days), 1);

        assert_eq!(max_clean_speech_streak(&[]), 0);
    }

    #[test]
    fn max_consecutive_dates_dedups_and_breaks() {
        let dates = vec![
            ym(2024, 1, 3),
            ym(2024, 1, 1),
            ym(2024, 1, 2),
            ym(2024, 1, 1),
            ym(2024, 1, 5),
        ];
        assert_eq!(max_consecutive_dates(&dates), 3);
        assert_eq!(max_consecutive_dates(&[]), 0);
        assert_eq!(max_consecutive_dates(&[ym(2024, 1, 7)]), 1);
        let dup_only = vec![ym(2024, 1, 1), ym(2024, 1, 1), ym(2024, 1, 1)];
        assert_eq!(max_consecutive_dates(&dup_only), 1);
    }

    #[test]
    fn select_top_rare_badges_keeps_max_level_and_sorts_by_rarity() {
        let items = vec![
            badge("stats_regular", 1, AchievementRarity::Rare, false, 100),
            badge("stats_regular", 3, AchievementRarity::Epic, false, 50),
            badge("daily_winner", 1, AchievementRarity::Common, false, 200),
            badge("nofuck_streak", 2, AchievementRarity::Legendary, false, 300),
            badge("clean_speech", 1, AchievementRarity::Epic, false, 150),
        ];
        let top = select_top_rare_badges(&items, 10);
        assert_eq!(top.len(), 4);

        let regular = top
            .iter()
            .find(|b| b.achievement_id == "stats_regular")
            .unwrap();
        assert_eq!(regular.level, 3);
        assert_eq!(regular.rarity, AchievementRarity::Epic);

        assert_eq!(top[0].achievement_id, "nofuck_streak");
        assert_eq!(top[0].rarity, AchievementRarity::Legendary);
        assert_eq!(top[1].achievement_id, "clean_speech");
        assert_eq!(top[2].achievement_id, "stats_regular");
        assert_eq!(top[3].achievement_id, "daily_winner");

        let limited = select_top_rare_badges(&items, 2);
        assert_eq!(limited.len(), 2);
    }

    #[test]
    fn render_summary_block_filters_masks_and_escapes() {
        let items = vec![
            pending("daily_winner", 1, AchievementRarity::Common, "Том", false),
            pending(
                "stats_veteran",
                2,
                AchievementRarity::Legendary,
                "Боб",
                false,
            ),
            pending("clean_speech", 1, AchievementRarity::Epic, "Элис", true),
            pending(
                "stats_erudite",
                1,
                AchievementRarity::Rare,
                "Том & Jerry <b>",
                false,
            ),
        ];
        let out = render_summary_block(&items).unwrap();

        assert!(!out.contains("Победитель дня"));
        assert!(out.contains("секретное достижение"));
        assert!(!out.contains("Чистая речь"));
        assert!(!out.contains("🧼"));
        assert!(out.contains("<b>Старожил</b> II"));
        assert!(out.contains("🕰"));
        assert!(out.contains("Легендарная"));
        assert!(out.contains("Том &amp; Jerry &lt;b&gt;"));
        assert!(!out.contains("Том & Jerry <b>"));
        assert!(out.contains("Все достижения: /me"));

        let many = vec![
            pending("stats_veteran", 2, AchievementRarity::Legendary, "A", false),
            pending("stats_erudite", 2, AchievementRarity::Epic, "B", false),
            pending("rep_kind_giver", 2, AchievementRarity::Epic, "C", false),
            pending(
                "quotes_golden_voice",
                1,
                AchievementRarity::Epic,
                "D",
                false,
            ),
            pending("quiz_five_days", 1, AchievementRarity::Epic, "E", false),
            pending("stats_voice", 3, AchievementRarity::Epic, "F", false),
            pending("daily_combo", 1, AchievementRarity::Rare, "G", false),
        ];
        let out_many = render_summary_block(&many).unwrap();
        let bullets = out_many
            .lines()
            .filter(|line| line.starts_with("• "))
            .count();
        assert_eq!(bullets, MAX_SUMMARY_ITEMS);
        assert!(!out_many.contains("Комбо"));
    }

    #[test]
    fn render_rare_post_skips_common_rare_and_masks_secret() {
        let common = pending("daily_winner", 1, AchievementRarity::Common, "Том", false);
        assert!(render_rare_post(&common).is_none());

        let rare = pending("daily_combo", 1, AchievementRarity::Rare, "Том", false);
        assert!(render_rare_post(&rare).is_none());

        let secret = pending("clean_speech", 1, AchievementRarity::Epic, "Элис", true);
        let out = render_rare_post(&secret).unwrap();
        assert!(out.contains("секретное достижение"));
        assert!(!out.contains("Чистая речь"));
        assert!(out.contains("Все достижения: /me"));

        let legendary = pending(
            "stats_veteran",
            2,
            AchievementRarity::Legendary,
            "Боб",
            false,
        );
        let out = render_rare_post(&legendary).unwrap();
        assert!(out.contains("<b>Старожил</b> II"));
        assert!(out.contains("🕰"));
        assert!(out.contains("Легендарная"));
        assert!(out.contains("Легендарная"));
        assert!(out.contains("Все достижения: /me"));
    }

    #[test]
    fn helpers_lookup_and_system_users() {
        assert!(find_achievement("stats_regular").is_some());
        assert!(find_achievement("nope").is_none());
        let (def, tier) = find_tier("stats_regular", 2).unwrap();
        assert_eq!(def.id, "stats_regular");
        assert_eq!(tier.threshold, 30);
        assert!(find_tier("stats_regular", 9).is_none());

        assert_eq!(level_roman(1), "I");
        assert_eq!(level_roman(2), "II");
        assert_eq!(level_roman(3), "III");
        assert_eq!(level_roman(0), "I");
        assert_eq!(level_roman(9), "I");

        assert!(is_system_or_bot_user(0, false));
        assert!(is_system_or_bot_user(-5, false));
        assert!(is_system_or_bot_user(1, true));
        assert!(is_system_or_bot_user(777_000, false));
        assert!(is_system_or_bot_user(1_087_968_824, false));
        assert!(is_system_or_bot_user(136_817_688, false));
        assert!(!is_system_or_bot_user(123, false));
    }

    #[test]
    fn delivery_parse_db_falls_back_to_summary() {
        assert_eq!(
            AchievementDelivery::parse_db("off"),
            AchievementDelivery::Off
        );
        assert_eq!(
            AchievementDelivery::parse_db("rare"),
            AchievementDelivery::Rare
        );
        assert_eq!(
            AchievementDelivery::parse_db("all_ephemeral"),
            AchievementDelivery::AllEphemeral
        );
        assert_eq!(
            AchievementDelivery::parse_db("summary"),
            AchievementDelivery::Summary
        );
        assert_eq!(
            AchievementDelivery::parse_db("mystery"),
            AchievementDelivery::Summary
        );
        assert_eq!(
            AchievementDelivery::parse_db(""),
            AchievementDelivery::Summary
        );
    }
}
