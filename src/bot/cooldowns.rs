use std::collections::HashMap;
use std::time::{Duration, Instant};

use moka::ops::compute::Op;
use moka::sync::Cache as SyncCache;

use crate::bot::commands::BotCommand;
use crate::config::{ChatCooldownSettings, CooldownsConfig};
use crate::features::text::{escape_html, format_ru_duration_accusative, format_ru_duration_exact};

pub const MAX_COOLDOWN_SECS: u64 = 86_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CooldownHit {
    User { remaining_secs: u64 },
    Global { remaining_secs: u64 },
}

/// How to inform the user when a command is blocked by cooldown without spamming the chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CooldownNoticeAction {
    /// Post one short standalone notice in the chat (not a reply) naming the user without a
    /// mention, and auto-delete it after a few seconds.
    ChatAutoDelete,
    /// Already told in this cooldown window (or an identical global notice is already visible in
    /// chat): ignore the command without replying anywhere.
    Silent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CooldownRejection {
    pub hit: CooldownHit,
    pub action: CooldownNoticeAction,
}

#[derive(Debug, Clone, Copy)]
struct UserNoticeState {
    window_start: Instant,
    limit_secs: u64,
}

#[derive(Clone)]
pub struct CommandCooldowns {
    user: SyncCache<(i64, i64, BotCommand), Instant>,
    global: SyncCache<(i64, BotCommand), Instant>,
    user_notices: SyncCache<(i64, i64, BotCommand), UserNoticeState>,
    chat_notices: SyncCache<(i64, BotCommand), Instant>,
}

pub fn limits_for_command(
    cfg: &CooldownsConfig,
    cmd: BotCommand,
    chat: Option<&ChatCooldownSettings>,
    user_id: Option<i64>,
) -> (u64, u64) {
    cfg.limits_for_keys(
        cmd.metric_name(),
        cmd.cooldown_key().metric_name(),
        cmd.has_default_cooldown(),
        cmd == BotCommand::AiAnek,
        chat,
        user_id,
    )
}

impl CommandCooldowns {
    pub fn new(cfg: &CooldownsConfig) -> Self {
        let ttl = Duration::from_secs(cfg.max_cooldown_secs().max(MAX_COOLDOWN_SECS));
        Self {
            user: SyncCache::builder()
                .max_capacity(20_000)
                .time_to_idle(ttl)
                .build(),
            global: SyncCache::builder()
                .max_capacity(5_000)
                .time_to_idle(ttl)
                .build(),
            user_notices: SyncCache::builder()
                .max_capacity(20_000)
                .time_to_idle(ttl)
                .build(),
            chat_notices: SyncCache::builder()
                .max_capacity(5_000)
                .time_to_idle(Duration::from_secs(120))
                .build(),
        }
    }

    pub fn user_entry_count(&self) -> usize {
        self.user.entry_count() as usize
    }

    pub fn global_entry_count(&self) -> usize {
        self.global.entry_count() as usize
    }

    /// Clear all in-memory cooldown timestamps and notice suppression state for a chat.
    pub fn clear_chat(&self, chat_id: i64) {
        let user_keys: Vec<_> = self
            .user
            .iter()
            .filter_map(|(k, _)| (k.0 == chat_id).then_some(*k))
            .collect();
        for key in user_keys {
            self.user.invalidate(&key);
        }
        let user_notice_keys: Vec<_> = self
            .user_notices
            .iter()
            .filter_map(|(k, _)| (k.0 == chat_id).then_some(*k))
            .collect();
        for key in user_notice_keys {
            self.user_notices.invalidate(&key);
        }
        for cmd in BotCommand::ALL {
            let bucket = cmd.cooldown_key();
            self.global.invalidate(&(chat_id, bucket));
            self.chat_notices.invalidate(&(chat_id, bucket));
        }
        self.run_pending_tasks();
    }

    /// Clear in-memory cooldown timestamps for one command (and its aliases) in a chat.
    pub fn clear_command(&self, chat_id: i64, cmd: BotCommand) {
        let bucket = cmd.cooldown_key();
        let user_keys: Vec<_> = self
            .user
            .iter()
            .filter_map(|(k, _)| (k.0 == chat_id && k.2 == bucket).then_some(*k))
            .collect();
        for key in user_keys {
            self.user.invalidate(&key);
        }
        let user_notice_keys: Vec<_> = self
            .user_notices
            .iter()
            .filter_map(|(k, _)| (k.0 == chat_id && k.2 == bucket).then_some(*k))
            .collect();
        for key in user_notice_keys {
            self.user_notices.invalidate(&key);
        }
        self.global.invalidate(&(chat_id, bucket));
        self.chat_notices.invalidate(&(chat_id, bucket));
        self.run_pending_tasks();
    }

    /// Clear in-memory cooldown timestamps for one user in a chat (all commands or one command).
    pub fn clear_user(&self, chat_id: i64, user_id: i64, cmd: Option<BotCommand>) {
        match cmd {
            Some(c) => {
                let bucket = c.cooldown_key();
                self.user.invalidate(&(chat_id, user_id, bucket));
                self.user_notices.invalidate(&(chat_id, user_id, bucket));
            }
            None => {
                for c in BotCommand::ALL {
                    let bucket = c.cooldown_key();
                    self.user.invalidate(&(chat_id, user_id, bucket));
                    self.user_notices.invalidate(&(chat_id, user_id, bucket));
                }
            }
        }
        self.run_pending_tasks();
    }

    fn run_pending_tasks(&self) {
        self.user.run_pending_tasks();
        self.global.run_pending_tasks();
        self.user_notices.run_pending_tasks();
        self.chat_notices.run_pending_tasks();
    }

    /// Check per-user and global (per-chat) cooldowns for `cmd` using global config + per-chat
    /// overrides. When allowed, records timestamps; when blocked, neither cooldown is extended and
    /// an anti-spam [`CooldownNoticeAction`] is chosen.
    pub fn check_and_record(
        &self,
        cfg: &CooldownsConfig,
        chat_settings: Option<&ChatCooldownSettings>,
        chat_id: i64,
        user_id: i64,
        cmd: BotCommand,
    ) -> Result<(), CooldownRejection> {
        self.check_and_record_at(cfg, chat_settings, chat_id, user_id, cmd, Instant::now())
    }

    pub(crate) fn check_and_record_at(
        &self,
        cfg: &CooldownsConfig,
        chat_settings: Option<&ChatCooldownSettings>,
        chat_id: i64,
        user_id: i64,
        cmd: BotCommand,
        now: Instant,
    ) -> Result<(), CooldownRejection> {
        let (user_secs, global_secs) = limits_for_command(cfg, cmd, chat_settings, Some(user_id));
        if user_secs == 0 && global_secs == 0 {
            return Ok(());
        }

        let key = cmd.cooldown_key();

        if user_secs > 0 && global_secs == 0 {
            return match claim_slot(&self.user, (chat_id, user_id, key), user_secs, now) {
                Ok(()) => {
                    self.chat_notices.invalidate(&(chat_id, key));
                    Ok(())
                }
                Err((remaining_secs, window_start)) => Err(self.classify_rejection(
                    cfg,
                    chat_id,
                    user_id,
                    key,
                    CooldownHit::User { remaining_secs },
                    window_start,
                    user_secs,
                    now,
                )),
            };
        }

        if user_secs == 0 {
            return match claim_slot(&self.global, (chat_id, key), global_secs, now) {
                Ok(()) => {
                    self.chat_notices.invalidate(&(chat_id, key));
                    Ok(())
                }
                Err((remaining_secs, window_start)) => Err(self.classify_rejection(
                    cfg,
                    chat_id,
                    user_id,
                    key,
                    CooldownHit::Global { remaining_secs },
                    window_start,
                    global_secs,
                    now,
                )),
            };
        }

        // Check per-user first without touching global so a user spamming their personal
        // cooldown cannot reset the chat-wide cooldown for everyone else.
        // If global is ALSO active with a longer remaining wait (when user_secs < global_secs),
        // report the longer global wait so the user isn't misled by a shorter timer.
        if let Some(prev) = self.user.get(&(chat_id, user_id, key)) {
            let elapsed = now.saturating_duration_since(prev).as_secs();
            if elapsed < user_secs {
                let user_rem = user_secs - elapsed;
                if let Some(g_prev) = self.global.get(&(chat_id, key)) {
                    let g_elapsed = now.saturating_duration_since(g_prev).as_secs();
                    if g_elapsed < global_secs {
                        let global_rem = global_secs - g_elapsed;
                        if global_rem > user_rem {
                            return Err(self.classify_rejection(
                                cfg,
                                chat_id,
                                user_id,
                                key,
                                CooldownHit::Global {
                                    remaining_secs: global_rem,
                                },
                                g_prev,
                                global_secs,
                                now,
                            ));
                        }
                    }
                }
                return Err(self.classify_rejection(
                    cfg,
                    chat_id,
                    user_id,
                    key,
                    CooldownHit::User {
                        remaining_secs: user_rem,
                    },
                    prev,
                    user_secs,
                    now,
                ));
            }
        }

        // Claim the global (per-chat) slot atomically; if blocked, do not penalize this user's
        // personal cooldown.
        if let Err((remaining_secs, window_start)) =
            claim_slot(&self.global, (chat_id, key), global_secs, now)
        {
            return Err(self.classify_rejection(
                cfg,
                chat_id,
                user_id,
                key,
                CooldownHit::Global { remaining_secs },
                window_start,
                global_secs,
                now,
            ));
        }

        self.user.insert((chat_id, user_id, key), now);
        self.chat_notices.invalidate(&(chat_id, key));
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn classify_rejection(
        &self,
        cfg: &CooldownsConfig,
        chat_id: i64,
        user_id: i64,
        key: BotCommand,
        hit: CooldownHit,
        window_start: Instant,
        limit_secs: u64,
        now: Instant,
    ) -> CooldownRejection {
        let mut action = CooldownNoticeAction::Silent;
        let dedup_window_secs = cfg.notice_delete_secs.max(3);

        self.user_notices
            .entry((chat_id, user_id, key))
            .and_compute_with(|maybe_entry| match maybe_entry.map(|e| *e.value()) {
                Some(prev)
                    if prev.window_start == window_start && prev.limit_secs == limit_secs =>
                {
                    action = CooldownNoticeAction::Silent;
                    Op::Nop
                }
                _ => {
                    let allow_chat = match hit {
                        CooldownHit::User { .. } => true,
                        CooldownHit::Global { .. } => {
                            claim_slot(&self.chat_notices, (chat_id, key), dedup_window_secs, now)
                                .is_ok()
                        }
                    };
                    action = if allow_chat {
                        CooldownNoticeAction::ChatAutoDelete
                    } else {
                        CooldownNoticeAction::Silent
                    };
                    Op::Put(UserNoticeState {
                        window_start,
                        limit_secs,
                    })
                }
            });

        CooldownRejection { hit, action }
    }
}

fn claim_slot<K>(
    cache: &SyncCache<K, Instant>,
    key: K,
    cooldown_secs: u64,
    now: Instant,
) -> Result<(), (u64, Instant)>
where
    K: std::hash::Hash + Eq + Send + Sync + 'static,
{
    let mut blocked: Option<(u64, Instant)> = None;
    cache.entry(key).and_compute_with(|maybe_entry| {
        if let Some(entry) = maybe_entry {
            let started = *entry.value();
            let elapsed = now.saturating_duration_since(started).as_secs();
            if elapsed < cooldown_secs {
                blocked = Some((cooldown_secs - elapsed, started));
                return Op::Nop;
            }
        }
        Op::Put(now)
    });
    match blocked {
        Some(info) => Err(info),
        None => Ok(()),
    }
}

pub fn format_chat_cooldown_notice(user_label: &str, cmd: BotCommand, hit: CooldownHit) -> String {
    let user = escape_html(user_label);
    let name = cmd.metric_name();
    match hit {
        CooldownHit::User { remaining_secs } => format!(
            "{user}, подождите еще {} перед повторным использованием /{name}. ⏳",
            format_ru_duration_accusative(remaining_secs as i64)
        ),
        CooldownHit::Global { remaining_secs } => format!(
            "{user}, команда /{name} недавно использовалась в чате. Подождите еще {}. ⏳",
            format_ru_duration_accusative(remaining_secs as i64)
        ),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyTargetKind {
    None,
    Human,
    BotOrChannel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CooldownTargetUser {
    Username(String),
    Replied,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CooldownCommandAction {
    Show,
    SetUser(u64),
    SetGlobal(u64),
    SetCommand {
        cmd: BotCommand,
        user_secs: u64,
        global_secs: Option<u64>,
    },
    SetTargetUser {
        target: CooldownTargetUser,
        cmd: Option<BotCommand>,
        secs: u64,
    },
    ResetAll,
    ResetCommand(BotCommand),
    ResetTargetUser {
        target: CooldownTargetUser,
        cmd: Option<BotCommand>,
    },
    UnsupportedReplyTarget,
    InvalidUsage,
}

/// Parse duration tokens like `0`, `off`, `выкл`, `15`, `15s`, `15с`, `2m`, `2м`, `1h`, `1ч`.
pub fn parse_duration_secs(raw: &str) -> Option<u64> {
    let lower = raw.trim().to_lowercase();
    if matches!(lower.as_str(), "off" | "выкл" | "выключить" | "нет") {
        return Some(0);
    }
    let (num_str, mult) =
        if let Some(n) = lower.strip_suffix('s').or_else(|| lower.strip_suffix('с')) {
            (n, 1u64)
        } else if let Some(n) = lower.strip_suffix('m').or_else(|| lower.strip_suffix('м')) {
            (n, 60u64)
        } else if let Some(n) = lower.strip_suffix('h').or_else(|| lower.strip_suffix('ч')) {
            (n, 3600u64)
        } else {
            (lower.as_str(), 1u64)
        };
    if num_str.is_empty() || !num_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value = num_str.parse::<u64>().ok()?;
    let total = value.checked_mul(mult)?;
    (total <= MAX_COOLDOWN_SECS).then_some(total)
}

pub fn parse_cooldown_args(args: &str, reply_target: ReplyTargetKind) -> CooldownCommandAction {
    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.is_empty() {
        return CooldownCommandAction::Show;
    }

    // Reply shorthand: `/cooldown 60` (or `/cooldown 0`) targets the replied human user directly.
    if tokens.len() == 1 && parse_duration_secs(tokens[0]).is_some() {
        return match reply_target {
            ReplyTargetKind::Human => CooldownCommandAction::SetTargetUser {
                target: CooldownTargetUser::Replied,
                cmd: None,
                secs: parse_duration_secs(tokens[0]).unwrap_or(0),
            },
            ReplyTargetKind::BotOrChannel => CooldownCommandAction::UnsupportedReplyTarget,
            ReplyTargetKind::None => CooldownCommandAction::InvalidUsage,
        };
    }

    let first = tokens[0].to_lowercase();
    match first.as_str() {
        "user" | "юзер" | "личный" | "личн" | "индивидуальный" => {
            if tokens.len() != 2 {
                return CooldownCommandAction::InvalidUsage;
            }
            return parse_duration_secs(tokens[1])
                .map(CooldownCommandAction::SetUser)
                .unwrap_or(CooldownCommandAction::InvalidUsage);
        }
        "global" | "чат" | "общий" | "глобальный" => {
            if tokens.len() != 2 {
                return CooldownCommandAction::InvalidUsage;
            }
            return parse_duration_secs(tokens[1])
                .map(CooldownCommandAction::SetGlobal)
                .unwrap_or(CooldownCommandAction::InvalidUsage);
        }
        "reset" | "сброс" | "сбросить" => {
            if tokens.len() == 1 {
                return match reply_target {
                    ReplyTargetKind::Human => CooldownCommandAction::ResetTargetUser {
                        target: CooldownTargetUser::Replied,
                        cmd: None,
                    },
                    // Never fall through to ResetAll when the admin replied to a bot or channel.
                    ReplyTargetKind::BotOrChannel => CooldownCommandAction::UnsupportedReplyTarget,
                    ReplyTargetKind::None => CooldownCommandAction::ResetAll,
                };
            }
            if let Some(username) = tokens[1].strip_prefix('@').filter(|u| !u.is_empty()) {
                return match tokens.len() {
                    2 => CooldownCommandAction::ResetTargetUser {
                        target: CooldownTargetUser::Username(username.to_owned()),
                        cmd: None,
                    },
                    3 => BotCommand::parse_name(tokens[2])
                        .filter(|c| c.supports_cooldown())
                        .map(|c| CooldownCommandAction::ResetTargetUser {
                            target: CooldownTargetUser::Username(username.to_owned()),
                            cmd: Some(c.cooldown_key()),
                        })
                        .unwrap_or(CooldownCommandAction::InvalidUsage),
                    _ => CooldownCommandAction::InvalidUsage,
                };
            }
            if tokens.len() == 2 {
                return BotCommand::parse_name(tokens[1])
                    .filter(|c| c.supports_cooldown())
                    .map(|c| match reply_target {
                        ReplyTargetKind::Human => CooldownCommandAction::ResetTargetUser {
                            target: CooldownTargetUser::Replied,
                            cmd: Some(c.cooldown_key()),
                        },
                        ReplyTargetKind::BotOrChannel => {
                            CooldownCommandAction::UnsupportedReplyTarget
                        }
                        ReplyTargetKind::None => {
                            CooldownCommandAction::ResetCommand(c.cooldown_key())
                        }
                    })
                    .unwrap_or(CooldownCommandAction::InvalidUsage);
            }
            return CooldownCommandAction::InvalidUsage;
        }
        _ => {}
    }

    // Per-target-user by @username: `/cooldown @nick 60`, `/cooldown @nick gif 120`
    if let Some(username) = tokens[0].strip_prefix('@').filter(|u| !u.is_empty()) {
        let target = CooldownTargetUser::Username(username.to_owned());
        return match tokens.len() {
            2 => parse_duration_secs(tokens[1])
                .map(|secs| CooldownCommandAction::SetTargetUser {
                    target,
                    cmd: None,
                    secs,
                })
                .unwrap_or(CooldownCommandAction::InvalidUsage),
            3 => {
                let Some(cmd) = BotCommand::parse_name(tokens[1])
                    .filter(|c| c.supports_cooldown())
                    .map(BotCommand::cooldown_key)
                else {
                    return CooldownCommandAction::InvalidUsage;
                };
                parse_duration_secs(tokens[2])
                    .map(|secs| CooldownCommandAction::SetTargetUser {
                        target,
                        cmd: Some(cmd),
                        secs,
                    })
                    .unwrap_or(CooldownCommandAction::InvalidUsage)
            }
            _ => CooldownCommandAction::InvalidUsage,
        };
    }

    let Some(cmd) = BotCommand::parse_name(tokens[0])
        .filter(|c| c.supports_cooldown())
        .map(BotCommand::cooldown_key)
    else {
        return CooldownCommandAction::InvalidUsage;
    };
    match tokens.len() {
        2 => {
            let Some(secs) = parse_duration_secs(tokens[1]) else {
                return CooldownCommandAction::InvalidUsage;
            };
            match reply_target {
                ReplyTargetKind::Human => CooldownCommandAction::SetTargetUser {
                    target: CooldownTargetUser::Replied,
                    cmd: Some(cmd),
                    secs,
                },
                ReplyTargetKind::BotOrChannel => CooldownCommandAction::UnsupportedReplyTarget,
                ReplyTargetKind::None => CooldownCommandAction::SetCommand {
                    cmd,
                    user_secs: secs,
                    global_secs: None,
                },
            }
        }
        3 => match (
            parse_duration_secs(tokens[1]),
            parse_duration_secs(tokens[2]),
        ) {
            (Some(user_secs), Some(global_secs)) => CooldownCommandAction::SetCommand {
                cmd,
                user_secs,
                global_secs: Some(global_secs),
            },
            _ => CooldownCommandAction::InvalidUsage,
        },
        _ => CooldownCommandAction::InvalidUsage,
    }
}

fn format_secs_label(secs: u64) -> String {
    if secs == 0 {
        "выкл".to_owned()
    } else {
        format_ru_duration_exact(secs as i64)
    }
}

pub fn format_cooldown_settings(
    cfg: &CooldownsConfig,
    chat: &ChatCooldownSettings,
    user_labels: &HashMap<i64, String>,
    updated_banner: bool,
) -> String {
    let (user_secs, global_secs) = cfg.effective_defaults(Some(chat));
    let prefix = if updated_banner {
        "Настройки кулдаунов обновлены.\n\n"
    } else {
        ""
    };

    let mut overrides: Vec<(&str, u64, u64)> = Vec::new();
    for cmd in BotCommand::ALL {
        if cmd != cmd.cooldown_key() || cmd == BotCommand::Cooldown {
            continue;
        }
        let name = cmd.metric_name();
        if chat.commands.contains_key(name) || cfg.commands.contains_key(name) {
            let (u, g) = limits_for_command(cfg, cmd, Some(chat), None);
            overrides.push((name, u, g));
        }
    }

    let overrides_block = if overrides.is_empty() {
        String::new()
    } else {
        let mut s = String::from("\n<b>По командам</b>\n");
        for (name, u, g) in overrides {
            s.push_str(&format!(
                "/{name}: личный {}, общий {}\n",
                format_secs_label(u),
                format_secs_label(g),
            ));
        }
        s
    };

    let users_block = if chat.users.is_empty() {
        String::new()
    } else {
        let mut user_entries: Vec<(i64, _)> = chat.users.iter().map(|(&id, v)| (id, v)).collect();
        user_entries.sort_unstable_by_key(|(id, _)| *id);
        let mut s = String::from("\n<b>По участникам</b>\n");
        for (uid, u_ov) in user_entries {
            let fallback = format!("id:{uid}");
            let label = user_labels
                .get(&uid)
                .map(String::as_str)
                .unwrap_or(&fallback);
            let mut parts: Vec<String> = Vec::new();
            if let Some(secs) = u_ov.default_secs {
                parts.push(format!("все команды ({})", format_secs_label(secs)));
            }
            let mut cmd_list: Vec<(&String, &u64)> = u_ov.commands.iter().collect();
            cmd_list.sort_by_key(|(k, _)| k.as_str());
            for (cname, &secs) in cmd_list {
                parts.push(format!("/{cname} ({})", format_secs_label(secs)));
            }
            if !parts.is_empty() {
                s.push_str(&format!("{}: {}\n", escape_html(label), parts.join(", ")));
            }
        }
        s
    };

    format!(
        "{prefix}<b>Кулдауны команд</b>\n\n\
         Личный (на участника): {}\n\
         Общий (на чат): {}\n\
         Команды по умолчанию: /anek, /ia, /achtung, /gif, /sticker, /q, /qtop, /stat, /me, /top, /toxic, /nomat, /rating, /rating_commands, /help, /settings, /changelog\n\
         {overrides_block}{users_block}\n\
         <b>Управление (только администраторы)</b>\n\
         Личный: <code>/cooldown user 15</code> (или <code>0</code> / <code>2m</code>)\n\
         Общий: <code>/cooldown global 5</code>\n\
         Команда: <code>/cooldown gif 30 10</code> (или <code>0 0</code>)\n\
         Участник: <code>/cooldown @ник 60</code> или <code>/cooldown @ник gif 120</code> (либо ответом <code>/cooldown 60</code>)\n\
         Сброс: <code>/cooldown reset</code>, <code>/cooldown reset gif</code>, <code>/cooldown reset @ник</code>",
        format_secs_label(user_secs),
        format_secs_label(global_secs),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CommandCooldownOverride;

    #[test]
    fn enforces_user_and_global_cooldowns_without_cross_penalizing() {
        let cfg = CooldownsConfig {
            user_secs: 10,
            global_secs: 5,
            notice_delete_secs: 5,
            commands: Default::default(),
        };
        let cds = CommandCooldowns::new(&cfg);
        let t0 = Instant::now();

        assert_eq!(
            cds.check_and_record_at(&cfg, None, -100, 1, BotCommand::Anek, t0),
            Ok(())
        );
        assert_eq!(
            cds.check_and_record_at(
                &cfg,
                None,
                -100,
                1,
                BotCommand::Anek,
                t0 + Duration::from_secs(2)
            ),
            Err(CooldownRejection {
                hit: CooldownHit::User { remaining_secs: 8 },
                action: CooldownNoticeAction::ChatAutoDelete,
            })
        );
        assert_eq!(
            cds.check_and_record_at(
                &cfg,
                None,
                -100,
                1,
                BotCommand::Anek,
                t0 + Duration::from_secs(3)
            ),
            Err(CooldownRejection {
                hit: CooldownHit::User { remaining_secs: 7 },
                action: CooldownNoticeAction::Silent,
            })
        );
        assert_eq!(
            cds.check_and_record_at(
                &cfg,
                None,
                -100,
                2,
                BotCommand::Anek,
                t0 + Duration::from_secs(2)
            ),
            Err(CooldownRejection {
                hit: CooldownHit::Global { remaining_secs: 3 },
                action: CooldownNoticeAction::ChatAutoDelete,
            })
        );
        assert_eq!(
            cds.check_and_record_at(
                &cfg,
                None,
                -100,
                3,
                BotCommand::Anek,
                t0 + Duration::from_secs(3)
            ),
            Err(CooldownRejection {
                hit: CooldownHit::Global { remaining_secs: 2 },
                action: CooldownNoticeAction::Silent,
            })
        );
        assert_eq!(
            cds.check_and_record_at(
                &cfg,
                None,
                -100,
                2,
                BotCommand::Anek,
                t0 + Duration::from_secs(6)
            ),
            Ok(())
        );
    }

    #[test]
    fn supports_per_chat_overrides_alias_buckets_and_per_user_precedence() {
        let cfg = CooldownsConfig {
            user_secs: 10,
            global_secs: 5,
            notice_delete_secs: 5,
            commands: Default::default(),
        };
        let mut chat = ChatCooldownSettings {
            user_secs: Some(20),
            global_secs: Some(0),
            commands: Default::default(),
            users: Default::default(),
        };
        chat.commands.insert(
            "gif".to_owned(),
            CommandCooldownOverride {
                user_secs: Some(30),
                global_secs: Some(8),
            },
        );
        chat.users.insert(
            99,
            crate::config::UserCooldownOverride {
                default_secs: Some(0),
                commands: Default::default(),
            },
        );
        let cds = CommandCooldowns::new(&cfg);
        let t0 = Instant::now();

        assert_eq!(
            cds.check_and_record_at(&cfg, Some(&chat), -100, 1, BotCommand::Gif, t0),
            Ok(())
        );
        assert_eq!(
            cds.check_and_record_at(
                &cfg,
                Some(&chat),
                -100,
                1,
                BotCommand::Gif,
                t0 + Duration::from_secs(2)
            ),
            Err(CooldownRejection {
                hit: CooldownHit::User { remaining_secs: 28 },
                action: CooldownNoticeAction::ChatAutoDelete,
            })
        );
        assert_eq!(
            cds.check_and_record_at(
                &cfg,
                Some(&chat),
                -100,
                99,
                BotCommand::Gif,
                t0 + Duration::from_secs(3)
            ),
            Ok(())
        );

        // Positive per-user override changes only user_secs without silently weakening global_secs.
        chat.users.insert(
            77,
            crate::config::UserCooldownOverride {
                default_secs: Some(3),
                commands: Default::default(),
            },
        );
        assert_eq!(
            limits_for_command(&cfg, BotCommand::Gif, Some(&chat), Some(77)),
            (3, 8)
        );
        // Zero per-user override is an explicit exemption from both personal and global limits.
        assert_eq!(
            limits_for_command(&cfg, BotCommand::Gif, Some(&chat), Some(99)),
            (0, 0)
        );

        // Keep config::canonical_cooldown_command strictly aligned with BotCommand::ALL.
        for cmd in BotCommand::ALL {
            let mapped = crate::config::canonical_cooldown_command(cmd.metric_name());
            if cmd.supports_cooldown() {
                assert_eq!(
                    mapped,
                    Some(cmd.cooldown_key().metric_name()),
                    "canonical_cooldown_command drifted for {cmd:?}"
                );
            } else {
                assert_eq!(
                    mapped, None,
                    "unsupported command {cmd:?} must not be accepted in [cooldowns.commands]"
                );
            }
        }
    }

    #[test]
    fn parses_admin_arguments_and_rejects_self_and_bot_replies() {
        assert_eq!(
            parse_cooldown_args("", ReplyTargetKind::None),
            CooldownCommandAction::Show
        );
        assert_eq!(
            parse_cooldown_args("user 15", ReplyTargetKind::None),
            CooldownCommandAction::SetUser(15)
        );
        assert_eq!(
            parse_cooldown_args("global выкл", ReplyTargetKind::None),
            CooldownCommandAction::SetGlobal(0)
        );
        assert_eq!(
            parse_cooldown_args("gif 1h", ReplyTargetKind::None),
            CooldownCommandAction::SetCommand {
                cmd: BotCommand::Gif,
                user_secs: 3600,
                global_secs: None,
            }
        );
        assert_eq!(
            parse_cooldown_args("60", ReplyTargetKind::Human),
            CooldownCommandAction::SetTargetUser {
                target: CooldownTargetUser::Replied,
                cmd: None,
                secs: 60,
            }
        );
        // Self limits and non-cooldown commands (admin/start) must return InvalidUsage.
        assert_eq!(
            parse_cooldown_args("self 90", ReplyTargetKind::None),
            CooldownCommandAction::InvalidUsage
        );
        assert_eq!(
            parse_cooldown_args("reset self", ReplyTargetKind::None),
            CooldownCommandAction::InvalidUsage
        );
        assert_eq!(
            parse_cooldown_args("qs 30", ReplyTargetKind::None),
            CooldownCommandAction::InvalidUsage
        );
        assert_eq!(
            parse_cooldown_args("gif_off 30", ReplyTargetKind::None),
            CooldownCommandAction::InvalidUsage
        );
        assert_eq!(
            parse_cooldown_args("start 15", ReplyTargetKind::None),
            CooldownCommandAction::InvalidUsage
        );
        // Replying to a bot/channel must refuse explicitly and NEVER fall through to ResetAll.
        assert_eq!(
            parse_cooldown_args("reset", ReplyTargetKind::BotOrChannel),
            CooldownCommandAction::UnsupportedReplyTarget
        );
        assert_eq!(
            parse_cooldown_args("reset gif", ReplyTargetKind::BotOrChannel),
            CooldownCommandAction::UnsupportedReplyTarget
        );
        assert_eq!(
            parse_cooldown_args("60", ReplyTargetKind::BotOrChannel),
            CooldownCommandAction::UnsupportedReplyTarget
        );
        assert_eq!(
            parse_cooldown_args("reset", ReplyTargetKind::None),
            CooldownCommandAction::ResetAll
        );
        assert_eq!(
            parse_cooldown_args("reset", ReplyTargetKind::Human),
            CooldownCommandAction::ResetTargetUser {
                target: CooldownTargetUser::Replied,
                cmd: None,
            }
        );
    }

    #[test]
    fn formats_settings_with_exact_seconds_no_emdash_and_no_mentions() {
        let cfg = CooldownsConfig::default();
        let mut chat = ChatCooldownSettings {
            user_secs: Some(15),
            global_secs: Some(75),
            ..Default::default()
        };
        chat.commands.insert(
            "gif".to_owned(),
            CommandCooldownOverride {
                user_secs: Some(45),
                global_secs: Some(0),
            },
        );
        chat.users.insert(
            42,
            crate::config::UserCooldownOverride {
                default_secs: Some(90),
                commands: Default::default(),
            },
        );
        let mut labels = HashMap::new();
        labels.insert(42, "Вася ＠vasya".to_owned());

        let text = format_cooldown_settings(&cfg, &chat, &labels, true);
        assert!(text.contains("15 секунд"));
        assert!(text.contains("1 минута 15 секунд"));
        assert!(text.contains("45 секунд"));
        assert!(text.contains("1 минута 30 секунд"));
        assert!(!text.contains('—'), "must not contain em-dash: {text}");
        assert!(!text.contains('ё'), "must not contain yo: {text}");
        assert!(!text.contains("@vasya"), "must not ping username: {text}");
    }

    #[test]
    fn clear_helpers_drop_active_timers_immediately() {
        let cfg = CooldownsConfig::default();
        let cooldowns = CommandCooldowns::new(&cfg);
        let mut chat = ChatCooldownSettings {
            user_secs: Some(60),
            global_secs: Some(60),
            ..Default::default()
        };
        let t0 = Instant::now();
        assert!(
            cooldowns
                .check_and_record_at(&cfg, Some(&chat), -1001, 10, BotCommand::Anek, t0)
                .is_ok()
        );
        assert!(
            cooldowns
                .check_and_record_at(&cfg, Some(&chat), -1001, 10, BotCommand::Help, t0)
                .is_ok()
        );
        assert!(
            cooldowns
                .check_and_record_at(
                    &cfg,
                    Some(&chat),
                    -1001,
                    10,
                    BotCommand::Anek,
                    t0 + Duration::from_secs(5)
                )
                .is_err()
        );

        cooldowns.clear_command(-1001, BotCommand::Anek);
        assert!(
            cooldowns
                .check_and_record_at(
                    &cfg,
                    Some(&chat),
                    -1001,
                    10,
                    BotCommand::Anek,
                    t0 + Duration::from_secs(5)
                )
                .is_ok()
        );
        assert!(
            cooldowns
                .check_and_record_at(
                    &cfg,
                    Some(&chat),
                    -1001,
                    10,
                    BotCommand::Help,
                    t0 + Duration::from_secs(5)
                )
                .is_err()
        );

        chat.global_secs = Some(0);
        cooldowns.clear_user(-1001, 10, Some(BotCommand::Help));
        assert!(
            cooldowns
                .check_and_record_at(
                    &cfg,
                    Some(&chat),
                    -1001,
                    10,
                    BotCommand::Help,
                    t0 + Duration::from_secs(6)
                )
                .is_ok()
        );

        cooldowns.clear_chat(-1001);
        assert_eq!(cooldowns.user_entry_count(), 0);
        assert_eq!(cooldowns.global_entry_count(), 0);
    }
}
