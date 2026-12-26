use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use sqlx::FromRow;
use teloxide::types::{ChatId, MessageId, ThreadId};

use crate::bot::commands::BotCommand;
use crate::bot::modules::{ChatModules, FeatureModule, sync_chat_commands};
use crate::bot::telegram::send_content_html_keep_parent;
use crate::db::daily_games::CallerParticipation;
use crate::features::text::escape_html;
use crate::webapp::middleware::{
    ApiError, VerifiedWebAppUser, WebAppRuntime, api_error, require_module, resolve_chat_timezone,
    verify_chat_admin_fresh, verify_chat_member,
};

/// Column list shared by the admin snapshot SELECT and the PATCH `RETURNING` clause.
/// Small integers are widened in SQL so decoding works for SMALLINT and INTEGER columns alike.
macro_rules! admin_settings_columns {
    () => {
        "module_stats, module_reputation, module_quotes, module_daily, \
         module_challenges, module_fun, module_miniapp, \
         archive_texts, delete_archive_on_leave, auto_cleanup_secs, \
         delete_trigger_commands, weekly_digest_enabled, daily_summary_enabled, daily_summary_remarks_enabled, \
         rating_enabled, nofuck_hardcore, release_notifications, \
         quiz_profanity_filter, achievement_delivery, home_thread_id, \
         mat_weekly_quiz_enabled, taboo_admin_only, tag_votes_enabled, \
         tag_vote_quorum::INT4 AS tag_vote_quorum, \
         tag_vote_duration_mins::INT4 AS tag_vote_duration_mins, \
         daily_autodraw_enabled, daily_autodraw_hour::INT4 AS daily_autodraw_hour"
    };
}

pub fn hub_routes() -> Router<Arc<WebAppRuntime>> {
    Router::new()
        .route("/api/v1/chats/{chat_id}/today", get(today_handler))
        .route(
            "/api/v1/chats/{chat_id}/reputation",
            get(reputation_handler),
        )
        .route("/api/v1/chats/{chat_id}/games", get(games_handler))
        .route(
            "/api/v1/chats/{chat_id}/games/reg",
            post(toggle_reg_handler),
        )
        .route("/api/v1/chats/{chat_id}/games/nomat", post(nomat_handler))
        .route("/api/v1/chats/{chat_id}/publish", post(publish_handler))
        .route("/api/v1/chats/{chat_id}/quotes", get(quotes_handler))
        .route(
            "/api/v1/chats/{chat_id}/achievements",
            get(achievements_handler),
        )
        .route("/api/v1/chats/{chat_id}/privacy", get(privacy_handler))
        .route(
            "/api/v1/chats/{chat_id}/privacy/quiz-opt-out",
            post(toggle_quiz_opt_out_handler),
        )
        .route(
            "/api/v1/chats/{chat_id}/privacy/achievement-mute",
            post(toggle_achievement_mute_handler),
        )
        .route(
            "/api/v1/chats/{chat_id}/privacy/forget-me",
            post(forget_me_handler),
        )
        .route(
            "/api/v1/chats/{chat_id}/admin/settings",
            get(get_admin_settings_handler).patch(patch_admin_settings_handler),
        )
        .route(
            "/api/v1/chats/{chat_id}/admin/daily",
            patch(patch_admin_daily_handler),
        )
        .route(
            "/api/v1/chats/{chat_id}/admin/quotes",
            patch(patch_admin_quotes_handler),
        )
        .route(
            "/api/v1/chats/{chat_id}/admin/rep-triggers",
            post(rep_triggers_handler),
        )
        .route(
            "/api/v1/chats/{chat_id}/admin/words-dict",
            post(words_dict_handler),
        )
        .route(
            "/api/v1/chats/{chat_id}/admin/purge-archive",
            post(purge_archive_handler),
        )
}

#[derive(FromRow)]
struct NamedValue {
    display_name: String,
    val: i64,
}

#[derive(FromRow)]
struct DailyWinnerRow {
    game_kind: String,
    display_name: String,
}

#[derive(FromRow)]
struct PackRow {
    id: i64,
    pack_name: String,
    pack_title: String,
    sticker_count: i32,
    is_active: bool,
}

#[derive(FromRow)]
struct AdminSettingsRow {
    module_stats: bool,
    module_reputation: bool,
    module_quotes: bool,
    module_daily: bool,
    module_challenges: bool,
    module_fun: bool,
    module_miniapp: bool,
    archive_texts: bool,
    delete_archive_on_leave: bool,
    auto_cleanup_secs: Option<i32>,
    delete_trigger_commands: bool,
    weekly_digest_enabled: bool,
    daily_summary_enabled: bool,
    daily_summary_remarks_enabled: bool,
    rating_enabled: bool,
    nofuck_hardcore: bool,
    release_notifications: bool,
    quiz_profanity_filter: bool,
    achievement_delivery: String,
    home_thread_id: Option<i64>,
    mat_weekly_quiz_enabled: bool,
    taboo_admin_only: bool,
    tag_votes_enabled: bool,
    tag_vote_quorum: i32,
    tag_vote_duration_mins: i32,
    daily_autodraw_enabled: bool,
    daily_autodraw_hour: i32,
}

#[derive(FromRow)]
struct WordDictRow {
    category: String,
    word: String,
}

async fn today_handler(
    user: VerifiedWebAppUser,
    Path(chat_id): Path<i64>,
    State(rt): State<Arc<WebAppRuntime>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _access = verify_chat_member(&rt, chat_id, user.user.id).await?;
    let pool = rt.state.db.pool();
    let tz = resolve_chat_timezone(pool, chat_id).await;
    let mods = rt
        .state
        .chat_settings()
        .chat_modules(chat_id)
        .await
        .map_err(|err| {
            tracing::warn!(
                chat_id,
                error = %err,
                "webapp today failed loading chat modules"
            );
            api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", "Ошибка БД.")
        })?;

    let msgs_today: i64 = if mods.is_enabled(FeatureModule::Stats) {
        sqlx::query_scalar(
            "SELECT COUNT(*)::BIGINT FROM messages
             WHERE chat_id = $1
               AND created_at >= (date_trunc('day', NOW() AT TIME ZONE $2) AT TIME ZONE $2)
               AND analytics_counted = TRUE",
        )
        .bind(chat_id)
        .bind(&tz)
        .fetch_one(pool)
        .await
        .unwrap_or(0)
    } else {
        0
    };

    let winners: Vec<DailyWinnerRow> = if mods.is_enabled(FeatureModule::Daily) {
        sqlx::query_as(
            r#"
            SELECT
                r.game_kind,
                COALESCE(
                    NULLIF(TRIM(CONCAT_WS(' ', u.first_name, u.last_name)), ''),
                    NULLIF(u.username, ''),
                    'id:' || r.winner_user_id::TEXT
                ) AS display_name
            FROM daily_game_rolls r
            LEFT JOIN users u ON u.user_id = r.winner_user_id
            WHERE r.chat_id = $1
              AND r.revealed = TRUE
              AND r.roll_date = (NOW() AT TIME ZONE $2)::date
            "#,
        )
        .bind(chat_id)
        .bind(&tz)
        .fetch_all(pool)
        .await
        .unwrap_or_default()
    } else {
        Vec::new()
    };

    let human_today = winners
        .iter()
        .find(|w| w.game_kind == "human")
        .map(|w| w.display_name.clone());
    let pidor_today = winners
        .iter()
        .find(|w| w.game_kind == "pidor")
        .map(|w| w.display_name.clone());

    let (toxic_holder, active_nomat) = if mods.is_enabled(FeatureModule::Challenges) {
        let toxic_holder: Option<String> = sqlx::query_scalar(
            r#"
            SELECT COALESCE(
                NULLIF(TRIM(CONCAT_WS(' ', u.first_name, u.last_name)), ''),
                NULLIF(u.username, ''),
                'id:' || t.current_user_id::TEXT
            )
            FROM toxic_state t
            LEFT JOIN users u ON u.user_id = t.current_user_id
            WHERE t.chat_id = $1 AND t.current_user_id IS NOT NULL
            "#,
        )
        .bind(chat_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();

        let active_nomat: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)::BIGINT FROM nofuck_challenges WHERE chat_id = $1 AND active = TRUE",
        )
        .bind(chat_id)
        .fetch_one(pool)
        .await
        .unwrap_or(0);

        (toxic_holder, active_nomat)
    } else {
        (None, 0)
    };

    let packs_count: i64 = if mods.is_enabled(FeatureModule::Quotes) {
        sqlx::query_scalar("SELECT COUNT(*)::BIGINT FROM sticker_packs WHERE chat_id = $1")
            .bind(chat_id)
            .fetch_one(pool)
            .await
            .unwrap_or(0)
    } else {
        0
    };

    Ok(Json(json!({
        "messages_today": msgs_today,
        "human_today": human_today,
        "pidor_today": pidor_today,
        "toxic_holder": toxic_holder,
        "active_nomat": active_nomat,
        "packs_count": packs_count,
        "modules": {
            "stats": mods.is_enabled(FeatureModule::Stats),
            "reputation": mods.is_enabled(FeatureModule::Reputation),
            "quotes": mods.is_enabled(FeatureModule::Quotes),
            "daily": mods.is_enabled(FeatureModule::Daily),
            "challenges": mods.is_enabled(FeatureModule::Challenges),
            "fun": mods.is_enabled(FeatureModule::Fun),
            "miniapp": mods.is_enabled(FeatureModule::MiniApp),
        },
    })))
}

#[cfg(feature = "daily")]
fn scheduled_roll_response(
    outcome: crate::bot::handlers::daily_games::ScheduledRollOutcome,
) -> (bool, &'static str, &'static str) {
    use crate::bot::handlers::daily_games::ScheduledRollOutcome;
    match outcome {
        ScheduledRollOutcome::Published => (true, "published", "Розыгрыш опубликован в чат."),
        ScheduledRollOutcome::AlreadyRolled => (
            false,
            "already_rolled",
            "Сегодня этот розыгрыш уже проведен.",
        ),
        ScheduledRollOutcome::InProgress => (false, "in_progress", "Розыгрыш уже выполняется."),
        ScheduledRollOutcome::Disabled => {
            (false, "disabled", "Розыгрыш отключен в настройках чата.")
        }
        ScheduledRollOutcome::NotEnoughPlayers => (
            false,
            "not_enough_players",
            "Недостаточно участников для розыгрыша (нужно минимум 2). Запишитесь во вкладке «Игры».",
        ),
        ScheduledRollOutcome::TransientError => (
            false,
            "transient_error",
            "Временная ошибка, попробуйте позже.",
        ),
    }
}

async fn reputation_handler(
    user: VerifiedWebAppUser,
    Path(chat_id): Path<i64>,
    State(rt): State<Arc<WebAppRuntime>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _access = verify_chat_member(&rt, chat_id, user.user.id).await?;
    require_module(&rt, chat_id, FeatureModule::Reputation).await?;
    let pool = rt.state.db.pool();

    let leaders: Vec<NamedValue> = sqlx::query_as(
        r#"
        SELECT
            COALESCE(
                NULLIF(TRIM(CONCAT_WS(' ', u.first_name, u.last_name)), ''),
                NULLIF(u.username, ''),
                'id:' || rb.user_id::TEXT
            ) AS display_name,
            rb.balance AS val
        FROM rep_balances rb
        LEFT JOIN users u ON u.user_id = rb.user_id
        WHERE rb.chat_id = $1
        ORDER BY rb.balance DESC, rb.user_id ASC
        LIMIT 15
        "#,
    )
    .bind(chat_id)
    .fetch_all(pool)
    .await
    .unwrap_or_default();

    let items: Vec<serde_json::Value> = leaders
        .into_iter()
        .map(|r| json!({ "name": r.display_name, "balance": r.val }))
        .collect();

    Ok(Json(json!({ "leaders": items })))
}

async fn games_handler(
    user: VerifiedWebAppUser,
    Path(chat_id): Path<i64>,
    State(rt): State<Arc<WebAppRuntime>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _access = verify_chat_member(&rt, chat_id, user.user.id).await?;
    let mods = rt
        .state
        .chat_settings()
        .chat_modules(chat_id)
        .await
        .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", "Ошибка БД."))?;
    if !mods.is_enabled(FeatureModule::Daily) && !mods.is_enabled(FeatureModule::Challenges) {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "module_disabled",
            "Игры дня и челленджи отключены в этом чате.",
        ));
    }
    let pool = rt.state.db.pool();
    let uid = user.user.id;

    let settings = crate::db::daily_games::get_settings(pool, chat_id)
        .await
        .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", "Ошибка БД."))?;
    let participation = crate::db::daily_games::get_caller_participation(pool, chat_id, uid)
        .await
        .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", "Ошибка БД."))?;
    let count = crate::db::daily_games::count_registered(pool, chat_id)
        .await
        .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", "Ошибка БД."))?;

    let nomat_active: bool = sqlx::query_scalar(
        "SELECT COALESCE(active, FALSE) FROM nofuck_challenges WHERE chat_id = $1 AND user_id = $2",
    )
    .bind(chat_id)
    .bind(uid)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .unwrap_or(false);

    let nomat_top: Vec<NamedValue> = sqlx::query_as(
        r#"
        SELECT
            COALESCE(
                NULLIF(TRIM(CONCAT_WS(' ', u.first_name, u.last_name)), ''),
                NULLIF(u.username, ''),
                'id:' || nc.user_id::TEXT
            ) AS display_name,
            EXTRACT(EPOCH FROM (NOW() - COALESCE(nc.started_at, NOW())))::BIGINT AS val
        FROM nofuck_challenges nc
        LEFT JOIN users u ON u.user_id = nc.user_id
        WHERE nc.chat_id = $1 AND nc.active = TRUE
        ORDER BY val DESC
        LIMIT 10
        "#,
    )
    .bind(chat_id)
    .fetch_all(pool)
    .await
    .unwrap_or_default();

    let daily_top: Vec<NamedValue> = sqlx::query_as(
        r#"
        SELECT
            COALESCE(
                NULLIF(TRIM(CONCAT_WS(' ', u.first_name, u.last_name)), ''),
                NULLIF(u.username, ''),
                'id:' || r.winner_user_id::TEXT
            ) AS display_name,
            COUNT(*)::BIGINT AS val
        FROM daily_game_rolls r
        LEFT JOIN users u ON u.user_id = r.winner_user_id
        WHERE r.chat_id = $1 AND r.revealed = TRUE
        GROUP BY r.winner_user_id, u.first_name, u.last_name, u.username
        ORDER BY val DESC
        LIMIT 10
        "#,
    )
    .bind(chat_id)
    .fetch_all(pool)
    .await
    .unwrap_or_default();

    Ok(Json(json!({
        "daily_enabled": mods.is_enabled(FeatureModule::Daily),
        "daily_pool_mode": settings.pool_mode.as_db(),
        "daily_registered": participation == CallerParticipation::Registered,
        "daily_opted_out": participation == CallerParticipation::OptedOut,
        "daily_participants_count": count,
        "nomat_active": nomat_active,
        "nomat_top": nomat_top.into_iter().map(|r| json!({ "name": r.display_name, "secs": r.val.max(0) })).collect::<Vec<_>>(),
        "daily_top": daily_top.into_iter().map(|r| json!({ "name": r.display_name, "wins": r.val })).collect::<Vec<_>>(),
    })))
}

/// Optional explicit target state for the daily registration toggle. Without a body (or
/// without the `registered` field) the handler flips the caller's current state.
#[derive(Debug, Default, Deserialize)]
struct RegTogglePayload {
    #[serde(default)]
    registered: Option<bool>,
    /// REG-1: explicit consent to rejoin after an earlier `/unreg`.
    #[serde(default)]
    confirm_rejoin: Option<bool>,
}

async fn toggle_reg_handler(
    user: VerifiedWebAppUser,
    Path(chat_id): Path<i64>,
    State(rt): State<Arc<WebAppRuntime>>,
    payload: Option<Json<RegTogglePayload>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _access = verify_chat_member(&rt, chat_id, user.user.id).await?;
    require_module(&rt, chat_id, FeatureModule::Daily).await?;
    let pool = rt.state.db.pool();
    let uid = user.user.id;

    crate::db::archive::upsert_user(
        pool,
        uid,
        user.user.username.as_deref(),
        &user.user.first_name,
        user.user.last_name.as_deref(),
        false,
    )
    .await
    .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", "Ошибка БД."))?;

    let participation = crate::db::daily_games::get_caller_participation(pool, chat_id, uid)
        .await
        .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", "Ошибка БД."))?;

    let (requested, confirm_rejoin) = match payload {
        Some(Json(p)) => (p.registered, p.confirm_rejoin == Some(true)),
        None => (None, false),
    };
    let want_registered = requested.unwrap_or(participation != CallerParticipation::Registered);
    if want_registered && participation == CallerParticipation::OptedOut && !confirm_rejoin {
        return Err(api_error(
            StatusCode::CONFLICT,
            "opted_out_confirm_required",
            "Вы ранее вышли из игр дня. Подтвердите возврат в игру.",
        ));
    }
    let new_registered = if want_registered {
        crate::db::daily_games::register_participant(pool, chat_id, uid)
            .await
            .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", "Ошибка БД."))?;
        true
    } else {
        crate::db::daily_games::unregister_participant(pool, chat_id, uid)
            .await
            .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", "Ошибка БД."))?;
        false
    };

    let count = crate::db::daily_games::count_registered(pool, chat_id)
        .await
        .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", "Ошибка БД."))?;

    Ok(Json(json!({
        "daily_registered": new_registered,
        "daily_opted_out": !new_registered,
        "daily_participants_count": count,
    })))
}

async fn nomat_handler(
    user: VerifiedWebAppUser,
    Path(chat_id): Path<i64>,
    State(rt): State<Arc<WebAppRuntime>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _access = verify_chat_member(&rt, chat_id, user.user.id).await?;
    require_module(&rt, chat_id, FeatureModule::Challenges).await?;
    let pool = rt.state.db.pool();
    let uid = user.user.id;

    sqlx::query(
        r#"
        INSERT INTO nofuck_challenges (chat_id, user_id, active, started_at, attempts, updated_at)
        VALUES ($1, $2, TRUE, NOW(), 1, NOW())
        ON CONFLICT (chat_id, user_id) DO UPDATE SET
            active = TRUE,
            started_at = CASE WHEN nofuck_challenges.active THEN nofuck_challenges.started_at ELSE NOW() END,
            attempts = CASE WHEN nofuck_challenges.active THEN nofuck_challenges.attempts ELSE nofuck_challenges.attempts + 1 END,
            updated_at = NOW()
        "#,
    )
    .bind(chat_id)
    .bind(uid)
    .execute(pool)
    .await
    .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", "Ошибка БД."))?;

    rt.state.active_nofuck.insert((chat_id, uid));
    Ok(Json(json!({ "nomat_active": true })))
}

#[derive(Deserialize)]
struct PublishPayload {
    action: String,
}

async fn publish_handler(
    user: VerifiedWebAppUser,
    Path(chat_id): Path<i64>,
    State(rt): State<Arc<WebAppRuntime>>,
    Json(body): Json<PublishPayload>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _access = verify_chat_member(&rt, chat_id, user.user.id).await?;
    let (required_mod, cooldown_cmd) = match body.action.as_str() {
        "human" => (FeatureModule::Daily, BotCommand::Human),
        "pidor" => (FeatureModule::Daily, BotCommand::Pidor),
        "anek" => (FeatureModule::Fun, BotCommand::Anek),
        _ => {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "unknown_action",
                "Неизвестное действие.",
            ));
        }
    };
    require_module(&rt, chat_id, required_mod).await?;

    let chat_cd = rt.state.chat_settings().chat_cooldowns(chat_id).await.ok();
    if let Err(rej) = rt.state.command_cooldowns.check_and_record(
        &rt.state.cfg.cooldowns,
        chat_cd.as_deref(),
        chat_id,
        user.user.id,
        cooldown_cmd,
    ) {
        let secs = match rej.hit {
            crate::bot::cooldowns::CooldownHit::User { remaining_secs }
            | crate::bot::cooldowns::CooldownHit::Global { remaining_secs } => {
                remaining_secs.max(1)
            }
        };
        return Err(api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "cooldown",
            &format!("Подождите {secs} сек. перед повторным запуском."),
        ));
    }

    let author_name = user.user.display_name();
    let author = escape_html(&author_name);
    let home_thread_id: Option<i64> =
        sqlx::query_scalar("SELECT home_thread_id FROM chats WHERE chat_id = $1")
            .bind(chat_id)
            .fetch_optional(rt.state.db.pool())
            .await
            .ok()
            .flatten()
            .flatten();
    let tid = home_thread_id
        .and_then(|v| i32::try_from(v).ok())
        .filter(|v| *v > 0)
        .map(|v| ThreadId(MessageId(v)));

    match body.action.as_str() {
        #[cfg(feature = "daily")]
        "human" | "pidor" => {
            let kind = if body.action == "human" {
                crate::features::daily_games::DailyGameKind::Human
            } else {
                crate::features::daily_games::DailyGameKind::Pidor
            };
            let outcome = crate::bot::handlers::daily_games::run_scheduled_daily_roll_outcome(
                &rt.bot,
                &rt.state,
                ChatId(chat_id),
                tid,
                kind,
                chrono::Utc::now(),
            )
            .await
            .map_err(|_| {
                api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "roll_error",
                    "Не удалось провести розыгрыш.",
                )
            })?;
            let (published, reason, message) = scheduled_roll_response(outcome);
            if !published {
                rt.state
                    .command_cooldowns
                    .clear_user(chat_id, user.user.id, Some(cooldown_cmd));
            }
            Ok(Json(json!({
                "ok": true,
                "published": published,
                "reason": reason,
                "message": message,
            })))
        }
        "anek" => {
            let joke = crate::db::anek::pop_lru_joke(rt.state.db.pool(), "random")
                .await
                .map_err(|_| {
                    api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", "Ошибка БД.")
                })?;
            let Some(joke) = joke else {
                return Err(api_error(
                    StatusCode::NOT_FOUND,
                    "empty_cache",
                    "В кэше пока нет анекдотов. Попробуйте /anek в чате.",
                ));
            };
            let html = format!(
                "😂 {}\n\n<i>По запросу {author}</i>",
                escape_html(&joke.body)
            );
            send_content_html_keep_parent(&rt.bot, &rt.state, ChatId(chat_id), tid, None, &html)
                .await
                .map_err(|_| {
                    api_error(
                        StatusCode::BAD_GATEWAY,
                        "send_failed",
                        "Не удалось отправить сообщение в чат.",
                    )
                })?;
            Ok(Json(json!({
                "ok": true,
                "published": true,
                "message": "Анекдот опубликован в чат."
            })))
        }
        _ => Err(api_error(
            StatusCode::BAD_REQUEST,
            "unknown_action",
            "Неизвестное действие.",
        )),
    }
}

async fn quotes_handler(
    user: VerifiedWebAppUser,
    Path(chat_id): Path<i64>,
    State(rt): State<Arc<WebAppRuntime>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _access = verify_chat_member(&rt, chat_id, user.user.id).await?;
    require_module(&rt, chat_id, FeatureModule::Quotes).await?;
    let pool = rt.state.db.pool();

    let packs: Vec<PackRow> = sqlx::query_as(
        "SELECT id, pack_name, pack_title, sticker_count, is_active
         FROM sticker_packs
         WHERE chat_id = $1
         ORDER BY is_active DESC, id ASC",
    )
    .bind(chat_id)
    .fetch_all(pool)
    .await
    .unwrap_or_default();

    let total_stickers: i64 = packs.iter().map(|p| i64::from(p.sticker_count)).sum();
    let pack_items: Vec<serde_json::Value> = packs
        .into_iter()
        .map(|p| {
            json!({
                "id": p.id,
                "pack_name": p.pack_name,
                "pack_title": p.pack_title,
                "sticker_count": p.sticker_count,
                "is_active": p.is_active,
                "url": format!("https://t.me/addstickers/{}", p.pack_name),
            })
        })
        .collect();

    Ok(Json(json!({
        "packs": pack_items,
        "total_stickers": total_stickers,
    })))
}

async fn achievements_handler(
    user: VerifiedWebAppUser,
    Path(chat_id): Path<i64>,
    State(rt): State<Arc<WebAppRuntime>>,
) -> Result<Json<crate::db::achievements::UserAchievementsShowcase>, ApiError> {
    let _access = verify_chat_member(&rt, chat_id, user.user.id).await?;
    if let Err(err) = rt
        .state
        .sync_user_achievements_debounced(chat_id, user.user.id)
        .await
    {
        tracing::warn!(
            chat_id,
            user_id = user.user.id,
            error = %err,
            "achievements sync before showcase failed"
        );
    }
    let showcase =
        crate::db::achievements::build_user_showcase(rt.state.db.pool(), chat_id, user.user.id)
            .await
            .map_err(|err| {
                tracing::warn!(
                    chat_id,
                    user_id = user.user.id,
                    error = %err,
                    "build_user_showcase failed"
                );
                api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", "Ошибка БД.")
            })?;
    Ok(Json(showcase))
}

#[derive(Deserialize)]
struct SetAchievementMuteBody {
    muted: Option<bool>,
}

async fn toggle_achievement_mute_handler(
    user: VerifiedWebAppUser,
    Path(chat_id): Path<i64>,
    State(rt): State<Arc<WebAppRuntime>>,
    body: Option<Json<SetAchievementMuteBody>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _access = verify_chat_member(&rt, chat_id, user.user.id).await?;
    let pool = rt.state.db.pool();
    let next = match body.and_then(|Json(b)| b.muted) {
        Some(m) => m,
        None => {
            let current =
                crate::db::achievements::is_achievement_muted(pool, chat_id, user.user.id)
                    .await
                    .map_err(|_| {
                        api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", "Ошибка БД.")
                    })?;
            !current
        }
    };
    crate::db::achievements::set_achievement_muted(pool, chat_id, user.user.id, next)
        .await
        .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", "Ошибка БД."))?;
    Ok(Json(json!({ "achievement_muted": next })))
}

async fn privacy_handler(
    user: VerifiedWebAppUser,
    Path(chat_id): Path<i64>,
    State(rt): State<Arc<WebAppRuntime>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _access = verify_chat_member(&rt, chat_id, user.user.id).await?;
    let pool = rt.state.db.pool();
    let uid = user.user.id;

    let archive_texts: bool =
        sqlx::query_scalar("SELECT archive_texts FROM chats WHERE chat_id = $1")
            .bind(chat_id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .unwrap_or(true);

    let quiz_opted_out: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM quote_game_opt_out WHERE chat_id = $1 AND user_id = $2)",
    )
    .bind(chat_id)
    .bind(uid)
    .fetch_one(pool)
    .await
    .unwrap_or(false);

    let archived_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::BIGINT FROM messages WHERE chat_id = $1 AND user_id = $2 AND text IS NOT NULL",
    )
    .bind(chat_id)
    .bind(uid)
    .fetch_one(pool)
    .await
    .unwrap_or(0);

    let achievement_muted = crate::db::achievements::is_achievement_muted(pool, chat_id, uid)
        .await
        .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", "Ошибка БД."))?;

    Ok(Json(json!({
        "archive_texts": archive_texts,
        "quiz_opted_out": quiz_opted_out,
        "achievement_muted": achievement_muted,
        "archived_text_messages": archived_count,
    })))
}

async fn toggle_quiz_opt_out_handler(
    user: VerifiedWebAppUser,
    Path(chat_id): Path<i64>,
    State(rt): State<Arc<WebAppRuntime>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _access = verify_chat_member(&rt, chat_id, user.user.id).await?;
    let pool = rt.state.db.pool();
    let uid = user.user.id;

    let removed = sqlx::query("DELETE FROM quote_game_opt_out WHERE chat_id = $1 AND user_id = $2")
        .bind(chat_id)
        .bind(uid)
        .execute(pool)
        .await
        .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", "Ошибка БД."))?
        .rows_affected();

    let opted_out = if removed > 0 {
        false
    } else {
        sqlx::query(
            "INSERT INTO quote_game_opt_out (chat_id, user_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(chat_id)
        .bind(uid)
        .execute(pool)
        .await
        .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", "Ошибка БД."))?;
        true
    };

    Ok(Json(json!({ "quiz_opted_out": opted_out })))
}

async fn forget_me_handler(
    user: VerifiedWebAppUser,
    Path(chat_id): Path<i64>,
    State(rt): State<Arc<WebAppRuntime>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _access = verify_chat_member(&rt, chat_id, user.user.id).await?;
    let redacted =
        crate::db::archive::redact_user_texts_in_chat(rt.state.db.pool(), chat_id, user.user.id)
            .await
            .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", "Ошибка БД."))?;
    rt.state
        .clear_achievement_dirty(Some(chat_id), user.user.id);

    Ok(Json(json!({ "ok": true, "redacted": redacted })))
}

fn on_off(v: bool) -> &'static str {
    if v {
        "включен"
    } else {
        "выключен"
    }
}

fn on_off_f(v: bool) -> &'static str {
    if v {
        "включена"
    } else {
        "выключена"
    }
}

fn on_off_n(v: bool) -> &'static str {
    if v {
        "включено"
    } else {
        "выключено"
    }
}

fn on_off_p(v: bool) -> &'static str {
    if v {
        "включены"
    } else {
        "выключены"
    }
}

fn db_failure(chat_id: i64, what: &'static str, err: impl std::fmt::Display) -> ApiError {
    tracing::warn!(chat_id, what, error = %err, "webapp admin db call failed");
    api_error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", "Ошибка БД.")
}

#[cfg(not(all(feature = "daily", feature = "quotes", feature = "reputation")))]
fn feature_disabled() -> ApiError {
    api_error(
        StatusCode::FORBIDDEN,
        "feature_disabled",
        "Эта функция отключена в данной сборке бота.",
    )
}

/// Loose emoji guard shared by sticker emoji and reputation emoji triggers.
#[cfg(any(feature = "quotes", feature = "reputation"))]
fn is_plausible_emoji(s: &str) -> bool {
    crate::features::text::is_single_emoji_grapheme(s)
}

#[cfg(feature = "reputation")]
fn is_plausible_trigger_word(s: &str) -> bool {
    let len = s.chars().count();
    (1..=32).contains(&len) && !s.chars().any(|ch| ch.is_control() || ch == ',')
}

#[cfg(feature = "daily")]
fn pool_mode_code(mode: &crate::features::daily_games::DailyPoolMode) -> &'static str {
    use crate::features::daily_games::DailyPoolMode;
    match mode {
        DailyPoolMode::Reg => "reg",
        DailyPoolMode::Active => "active",
    }
}

#[cfg(feature = "daily")]
fn pool_mode_label(mode: &crate::features::daily_games::DailyPoolMode) -> &'static str {
    use crate::features::daily_games::DailyPoolMode;
    match mode {
        DailyPoolMode::Reg => "по регистрации (/reg)",
        DailyPoolMode::Active => "активные участники",
    }
}

#[cfg(feature = "daily")]
fn daily_settings_json(s: &crate::db::daily_games::DailyGameSettings) -> serde_json::Value {
    json!({
        "pool_mode": pool_mode_code(&s.pool_mode),
        "active_days": s.active_days,
        "timezone": s.timezone,
        "sticker_enabled": s.sticker_enabled,
        "pidor_enabled": s.pidor_enabled,
        "human_enabled": s.human_enabled,
    })
}

#[cfg(feature = "quotes")]
fn quote_settings_json(s: &crate::db::quotes::QuoteSettings) -> serde_json::Value {
    json!({
        "output_format": s.output_format,
        "bubble_style": s.bubble_style,
        "backdrop_style": s.backdrop_style,
        "partial_quote_mode": s.partial_quote_mode,
        "include_reply": s.include_reply,
        "include_media": s.include_media,
        "smart_crop": s.smart_crop,
        "show_role_badge": s.show_role_badge,
        "show_topic_badge": s.show_topic_badge,
        "sticker_emoji": s.sticker_emoji,
    })
}

#[cfg(feature = "quotes")]
fn quote_options_json() -> serde_json::Value {
    json!({
        "output_format": QUOTE_OUTPUT_FORMATS,
        "bubble_style": QUOTE_BUBBLE_STYLES,
        "backdrop_style": QUOTE_BACKDROP_STYLES,
        "partial_quote_mode": QUOTE_PARTIAL_MODES,
    })
}

#[cfg(feature = "quotes")]
fn check_quote_choice(
    value: Option<&str>,
    allowed: &[&str],
    code: &str,
    message: &str,
) -> Result<(), ApiError> {
    match value {
        Some(v) if !allowed.contains(&v) => Err(api_error(StatusCode::BAD_REQUEST, code, message)),
        _ => Ok(()),
    }
}

#[cfg(feature = "reputation")]
fn rep_triggers_json(t: &crate::db::rep::ChatRepTriggers) -> serde_json::Value {
    json!({
        "plus_words": t.pos_words,
        "minus_words": t.neg_words,
        "plus_emojis": t.pos_emojis,
        "minus_emojis": t.neg_emojis,
    })
}

async fn load_word_dicts(pool: &sqlx::PgPool, chat_id: i64) -> Result<serde_json::Value, ApiError> {
    let rows: Vec<WordDictRow> = sqlx::query_as(
        "SELECT category::TEXT AS category, word
         FROM chat_word_dictionaries
         WHERE chat_id = $1 AND category::TEXT IN ('slang', 'toxic')
         ORDER BY 1, 2",
    )
    .bind(chat_id)
    .fetch_all(pool)
    .await
    .map_err(|err| db_failure(chat_id, "word dictionaries", err))?;

    let mut slang: Vec<String> = Vec::new();
    let mut toxic: Vec<String> = Vec::new();
    for row in rows {
        if row.category == "slang" {
            slang.push(row.word);
        } else {
            toxic.push(row.word);
        }
    }
    Ok(json!({ "slang": slang, "toxic": toxic }))
}

async fn get_admin_settings_handler(
    user: VerifiedWebAppUser,
    Path(chat_id): Path<i64>,
    State(rt): State<Arc<WebAppRuntime>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let access = verify_chat_member(&rt, chat_id, user.user.id).await?;
    if !access.is_admin() {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "admin_only",
            "Настройки доступны только администраторам чата.",
        ));
    }
    let pool = rt.state.db.pool();
    let row: AdminSettingsRow = sqlx::query_as(concat!(
        "SELECT ",
        admin_settings_columns!(),
        " FROM chats WHERE chat_id = $1"
    ))
    .bind(chat_id)
    .fetch_one(pool)
    .await
    .map_err(|err| match err {
        sqlx::Error::RowNotFound => api_error(StatusCode::NOT_FOUND, "not_found", "Чат не найден."),
        other => db_failure(chat_id, "admin settings snapshot", other),
    })?;

    let effective_cleanup = row
        .auto_cleanup_secs
        .map(|v| v.max(0) as u64)
        .unwrap_or(rt.state.cfg.telegram.auto_cleanup_secs);

    let perms =
        crate::bot::dm_settings::probe_bot_group_permissions(&rt.bot, &rt.state, chat_id).await;
    let global_cooldown_secs = effective_global_cooldown_secs(&rt, chat_id).await;
    let word_dicts = load_word_dicts(pool, chat_id).await?;

    #[cfg(feature = "daily")]
    let daily_settings = {
        let settings = crate::db::daily_games::get_settings(pool, chat_id)
            .await
            .map_err(|err| db_failure(chat_id, "daily settings", err))?;
        daily_settings_json(&settings)
    };
    #[cfg(not(feature = "daily"))]
    let daily_settings = serde_json::Value::Null;

    #[cfg(feature = "quotes")]
    let (quote_settings, quote_options) = {
        let settings =
            crate::db::quotes::get_or_default_settings(pool, chat_id, quote_default_scale(&rt))
                .await
                .map_err(|err| db_failure(chat_id, "quote settings", err))?;
        (quote_settings_json(&settings), quote_options_json())
    };
    #[cfg(not(feature = "quotes"))]
    let (quote_settings, quote_options) = (serde_json::Value::Null, serde_json::Value::Null);

    #[cfg(feature = "reputation")]
    let rep_triggers = {
        let triggers = crate::db::rep::get_chat_triggers(pool, chat_id)
            .await
            .map_err(|err| db_failure(chat_id, "rep triggers", err))?;
        rep_triggers_json(&triggers)
    };
    #[cfg(not(feature = "reputation"))]
    let rep_triggers = serde_json::Value::Null;

    // Two objects keep each `json!` well under the default macro recursion limit.
    let mut snapshot = json!({
        "module_stats": row.module_stats,
        "module_reputation": row.module_reputation,
        "module_quotes": row.module_quotes,
        "module_daily": row.module_daily,
        "module_challenges": row.module_challenges,
        "module_fun": row.module_fun,
        "module_miniapp": row.module_miniapp,
        "archive_texts": row.archive_texts,
        "delete_archive_on_leave": row.delete_archive_on_leave,
        "auto_cleanup_secs": effective_cleanup,
        "delete_trigger_commands": row.delete_trigger_commands,
        "weekly_digest_enabled": row.weekly_digest_enabled,
        "daily_summary_enabled": row.daily_summary_enabled,
        "daily_summary_remarks_enabled": row.daily_summary_remarks_enabled,
        "rating_enabled": row.rating_enabled,
        "nofuck_hardcore": row.nofuck_hardcore,
        "release_notifications": row.release_notifications,
        "quiz_profanity_filter": row.quiz_profanity_filter,
        "achievement_delivery": row.achievement_delivery,
    });
    let extra = json!({
        "bot_permissions": {
            "is_admin": perms.is_admin,
            "can_read_all_messages": perms.can_read_all_messages,
            "can_delete_messages": perms.can_delete_messages,
            "probed": perms.probed,
        },
        "auto_cleanup_raw": row.auto_cleanup_secs,
        "global_cooldown_secs": global_cooldown_secs,
        "home_thread_id": row.home_thread_id,
        "mat_weekly_quiz_enabled": row.mat_weekly_quiz_enabled,
        "taboo_admin_only": row.taboo_admin_only,
        "tag_votes_enabled": row.tag_votes_enabled,
        "tag_vote_quorum": row.tag_vote_quorum,
        "tag_vote_duration_mins": row.tag_vote_duration_mins,
        "daily_autodraw_enabled": row.daily_autodraw_enabled,
        "daily_autodraw_hour": row.daily_autodraw_hour,
        "daily_settings": daily_settings,
        "quote_settings": quote_settings,
        "quote_options": quote_options,
        "rep_triggers": rep_triggers,
        "word_dicts": word_dicts,
    });
    if let (Some(dst), serde_json::Value::Object(src)) = (snapshot.as_object_mut(), extra) {
        dst.extend(src);
    }
    Ok(Json(snapshot))
}

#[derive(Deserialize)]
struct PatchAdminSettings {
    module_stats: Option<bool>,
    module_reputation: Option<bool>,
    module_quotes: Option<bool>,
    module_daily: Option<bool>,
    module_challenges: Option<bool>,
    module_fun: Option<bool>,
    module_miniapp: Option<bool>,
    archive_texts: Option<bool>,
    delete_archive_on_leave: Option<bool>,
    auto_cleanup_secs: Option<i32>,
    delete_trigger_commands: Option<bool>,
    weekly_digest_enabled: Option<bool>,
    daily_summary_enabled: Option<bool>,
    daily_summary_remarks_enabled: Option<bool>,
    rating_enabled: Option<bool>,
    nofuck_hardcore: Option<bool>,
    release_notifications: Option<bool>,
    quiz_profanity_filter: Option<bool>,
    achievement_delivery: Option<String>,
    global_cooldown_secs: Option<i32>,
    reset_home_thread: Option<bool>,
    mat_weekly_quiz_enabled: Option<bool>,
    taboo_admin_only: Option<bool>,
    tag_votes_enabled: Option<bool>,
    tag_vote_quorum: Option<i16>,
    tag_vote_duration_mins: Option<i16>,
    daily_autodraw_enabled: Option<bool>,
    daily_autodraw_hour: Option<i16>,
}

async fn patch_admin_settings_handler(
    user: VerifiedWebAppUser,
    Path(chat_id): Path<i64>,
    State(rt): State<Arc<WebAppRuntime>>,
    Json(body): Json<PatchAdminSettings>,
) -> Result<Json<serde_json::Value>, ApiError> {
    verify_chat_admin_fresh(&rt, chat_id, user.user.id).await?;

    if let Some(secs) = body.auto_cleanup_secs
        && secs != 0
        && !(10..=3600).contains(&secs)
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid_cleanup",
            "Интервал очистки должен быть 0 или от 10 до 3600 секунд.",
        ));
    }
    if let Some(secs) = body.global_cooldown_secs
        && !(0..=3600).contains(&secs)
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid_cooldown",
            "Общий кулдаун должен быть от 0 до 3600 секунд.",
        ));
    }
    if let Some(quorum) = body.tag_vote_quorum
        && !(2..=10).contains(&quorum)
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid_tag_vote_quorum",
            "Кворум голосования должен быть от 2 до 10.",
        ));
    }
    if let Some(mins) = body.tag_vote_duration_mins
        && !(5..=120).contains(&mins)
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid_tag_vote_duration",
            "Длительность голосования должна быть от 5 до 120 минут.",
        ));
    }
    if let Some(hour) = body.daily_autodraw_hour
        && !(0..=23).contains(&hour)
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid_autodraw_hour",
            "Час авторозыгрыша должен быть от 0 до 23.",
        ));
    }
    let parsed_delivery = match body.achievement_delivery.as_deref() {
        None => None,
        Some("off") => Some(crate::features::achievements::AchievementDelivery::Off),
        Some("summary") => Some(crate::features::achievements::AchievementDelivery::Summary),
        Some("rare") => Some(crate::features::achievements::AchievementDelivery::Rare),
        Some(_) => {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "invalid_achievement_delivery",
                "Недопустимый режим анонсов достижений.",
            ));
        }
    };
    let reset_home_thread = body.reset_home_thread == Some(true);

    let rt = rt.clone();
    tokio::spawn(async move {
        let updated: AdminSettingsRow = sqlx::query_as(concat!(
            "UPDATE chats SET
            module_stats = COALESCE($2, module_stats),
            module_reputation = COALESCE($3, module_reputation),
            module_quotes = COALESCE($4, module_quotes),
            module_daily = COALESCE($5, module_daily),
            module_challenges = COALESCE($6, module_challenges),
            module_fun = COALESCE($7, module_fun),
            module_miniapp = COALESCE($8, module_miniapp),
            archive_texts = COALESCE($9, archive_texts),
            delete_archive_on_leave = COALESCE($10, delete_archive_on_leave),
            auto_cleanup_secs = COALESCE($11, auto_cleanup_secs),
            delete_trigger_commands = COALESCE($12, delete_trigger_commands),
            weekly_digest_enabled = COALESCE($13, weekly_digest_enabled),
            daily_summary_enabled = COALESCE($14, daily_summary_enabled),
            rating_enabled = COALESCE($15, rating_enabled),
            nofuck_hardcore = COALESCE($16, nofuck_hardcore),
            release_notifications = COALESCE($17, release_notifications),
            quiz_profanity_filter = COALESCE($18, quiz_profanity_filter),
            achievement_delivery = COALESCE($19, achievement_delivery),
            home_thread_id = CASE WHEN $20 THEN NULL ELSE home_thread_id END,
            mat_weekly_quiz_enabled = COALESCE($21, mat_weekly_quiz_enabled),
            taboo_admin_only = COALESCE($22, taboo_admin_only),
            tag_votes_enabled = COALESCE($23, tag_votes_enabled),
            tag_vote_quorum = COALESCE($24::INT4, tag_vote_quorum),
            tag_vote_duration_mins = COALESCE($25::INT4, tag_vote_duration_mins),
            daily_autodraw_enabled = COALESCE($26, daily_autodraw_enabled),
            daily_autodraw_hour = COALESCE($27::INT4, daily_autodraw_hour),
            daily_summary_remarks_enabled = COALESCE($28, daily_summary_remarks_enabled),
            updated_at = NOW()
         WHERE chat_id = $1
         RETURNING ",
            admin_settings_columns!()
        ))
        .bind(chat_id)
        .bind(body.module_stats)
        .bind(body.module_reputation)
        .bind(body.module_quotes)
        .bind(body.module_daily)
        .bind(body.module_challenges)
        .bind(body.module_fun)
        .bind(body.module_miniapp)
        .bind(body.archive_texts)
        .bind(body.delete_archive_on_leave)
        .bind(body.auto_cleanup_secs)
        .bind(body.delete_trigger_commands)
        .bind(body.weekly_digest_enabled)
        .bind(body.daily_summary_enabled)
        .bind(body.rating_enabled)
        .bind(body.nofuck_hardcore)
        .bind(body.release_notifications)
        .bind(body.quiz_profanity_filter)
        .bind(parsed_delivery.map(|d| d.as_str()))
        .bind(reset_home_thread)
        .bind(body.mat_weekly_quiz_enabled)
        .bind(body.taboo_admin_only)
        .bind(body.tag_votes_enabled)
        .bind(body.tag_vote_quorum.map(i32::from))
        .bind(body.tag_vote_duration_mins.map(i32::from))
        .bind(body.daily_autodraw_enabled)
        .bind(body.daily_autodraw_hour.map(i32::from))
        .bind(body.daily_summary_remarks_enabled)
        .fetch_one(rt.state.db.pool())
        .await
        .map_err(|err| {
            tracing::warn!(chat_id, error = %err, "webapp admin settings update failed");
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "Не удалось сохранить настройки.",
            )
        })?;

        rt.state.chat_settings().invalidate_chat(chat_id);

        if let Some(secs) = body.global_cooldown_secs {
            apply_global_cooldown(&rt, chat_id, secs).await?;
        }

        // Fork 4B: `major = true` only for modules and archive retention; everything else
        // goes into the shared 15s debounced audit queue as a minor change.
        let mut audit_entries: Vec<(bool, String)> = Vec::new();
        if let Some(v) = body.daily_summary_remarks_enabled {
            audit_entries.push((false, format!("Ремарки Словобота: {}", on_off(v))));
        }
        if let Some(v) = body.module_stats {
            audit_entries.push((true, format!("Модуль «Статистика»: {}", on_off(v))));
        }
        if let Some(v) = body.module_reputation {
            audit_entries.push((true, format!("Модуль «Репутация»: {}", on_off(v))));
        }
        if let Some(v) = body.module_quotes {
            audit_entries.push((true, format!("Модуль «Цитаты»: {}", on_off(v))));
        }
        if let Some(v) = body.module_daily {
            audit_entries.push((true, format!("Модуль «Игры дня»: {}", on_off(v))));
        }
        if let Some(v) = body.module_challenges {
            audit_entries.push((true, format!("Модуль «Токсик и челленджи»: {}", on_off(v))));
        }
        if let Some(v) = body.module_fun {
            audit_entries.push((true, format!("Модуль «Анекдоты и медиа»: {}", on_off(v))));
        }
        if let Some(v) = body.module_miniapp {
            audit_entries.push((true, format!("Викторина «Угадай цитату»: {}", on_off_f(v))));
        }
        if let Some(v) = body.archive_texts {
            audit_entries.push((true, format!("Архив текстов: {}", on_off(v))));
        }
        if let Some(v) = body.delete_archive_on_leave {
            audit_entries.push((
                true,
                format!("Очистка архива при выходе бота: {}", on_off_f(v)),
            ));
        }
        if let Some(v) = body.auto_cleanup_secs {
            let label = if v <= 0 {
                "выключено".to_owned()
            } else {
                format!("{v} сек")
            };
            audit_entries.push((false, format!("Автоудаление ответов: {label}")));
        }
        if let Some(v) = body.delete_trigger_commands {
            audit_entries.push((false, format!("Удаление команд-триггеров: {}", on_off_n(v))));
        }
        if let Some(v) = body.global_cooldown_secs {
            let label = if v <= 0 {
                "выключен".to_owned()
            } else {
                format!("{v} сек")
            };
            audit_entries.push((false, format!("Общий кулдаун команд: {label}")));
        }
        if reset_home_thread {
            audit_entries.push((false, "Домашняя тема бота сброшена".to_owned()));
        }
        if let Some(v) = body.weekly_digest_enabled {
            audit_entries.push((false, format!("Воскресный дайджест: {}", on_off(v))));
        }
        if let Some(v) = body.daily_summary_enabled {
            audit_entries.push((
                false,
                format!("Ежедневное саммари в 21:55: {}", on_off_n(v)),
            ));
        }
        if let Some(v) = body.mat_weekly_quiz_enabled {
            audit_entries.push((false, format!("Недельный мат-квиз: {}", on_off(v))));
        }
        if let Some(v) = body.rating_enabled {
            audit_entries.push((false, format!("Уведомления о репутации: {}", on_off_p(v))));
        }
        if let Some(v) = body.tag_votes_enabled {
            audit_entries.push((false, format!("Голосования за теги: {}", on_off_p(v))));
        }
        if let Some(v) = body.tag_vote_quorum {
            audit_entries.push((false, format!("Кворум голосования за теги: {v}")));
        }
        if let Some(v) = body.tag_vote_duration_mins {
            audit_entries.push((false, format!("Длительность голосования за теги: {v} мин")));
        }
        if let Some(v) = body.nofuck_hardcore {
            audit_entries.push((false, format!("Хардкор «Без мата»: {}", on_off(v))));
        }
        if let Some(v) = body.taboo_admin_only {
            audit_entries.push((false, format!("Табу только для админов: {}", on_off_n(v))));
        }
        if let Some(v) = body.release_notifications {
            audit_entries.push((false, format!("Уведомления о релизах: {}", on_off_p(v))));
        }
        if let Some(v) = body.quiz_profanity_filter {
            audit_entries.push((false, format!("Фильтр мата в викторине: {}", on_off(v))));
        }
        if let Some(v) = body.daily_autodraw_enabled {
            audit_entries.push((false, format!("Авторозыгрыш игр дня: {}", on_off(v))));
        }
        if let Some(v) = body.daily_autodraw_hour {
            audit_entries.push((false, format!("Час авторозыгрыша игр дня: {v:02}:00")));
        }
        if let Some(delivery) = parsed_delivery {
            audit_entries.push((false, format!("Анонсы достижений: {}", delivery.label())));
        }

        for (major, line) in audit_entries {
            crate::bot::dm_settings::record_audit_change(&rt.bot, &rt.state, chat_id, major, line)
                .await;
        }

        let modules_changed = body.module_stats.is_some()
            || body.module_reputation.is_some()
            || body.module_quotes.is_some()
            || body.module_daily.is_some()
            || body.module_challenges.is_some()
            || body.module_fun.is_some()
            || body.module_miniapp.is_some();
        if modules_changed {
            let new_mods = ChatModules {
                stats: updated.module_stats,
                reputation: updated.module_reputation,
                quotes: updated.module_quotes,
                daily: updated.module_daily,
                challenges: updated.module_challenges,
                fun: updated.module_fun,
                miniapp: updated.module_miniapp,
            };
            let _ = sync_chat_commands(&rt.bot, &rt.state, ChatId(chat_id), new_mods).await;
        }
        Ok::<(), ApiError>(())
    })
    .await
    .map_err(|err| {
        tracing::error!(chat_id, error = %err, "admin settings task failed");
        api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "task_failed",
            "Не удалось сохранить настройки.",
        )
    })??;

    Ok(Json(json!({ "ok": true })))
}

#[cfg(feature = "daily")]
#[derive(Deserialize)]
struct PatchDailySettings {
    pool_mode: Option<String>,
    active_days: Option<i32>,
    timezone: Option<String>,
    sticker_enabled: Option<bool>,
    pidor_enabled: Option<bool>,
    human_enabled: Option<bool>,
}

#[cfg(feature = "daily")]
async fn patch_admin_daily_handler(
    user: VerifiedWebAppUser,
    Path(chat_id): Path<i64>,
    State(rt): State<Arc<WebAppRuntime>>,
    Json(body): Json<PatchDailySettings>,
) -> Result<Json<serde_json::Value>, ApiError> {
    use crate::db::daily_games as db_daily;
    use crate::features::daily_games::{DailyGameKind, DailyPoolMode};

    verify_chat_admin_fresh(&rt, chat_id, user.user.id).await?;

    let new_mode = match body.pool_mode.as_deref() {
        None => None,
        Some("reg") => Some(DailyPoolMode::Reg),
        Some("active") => Some(DailyPoolMode::Active),
        Some(_) => {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "invalid_pool_mode",
                "Недопустимый режим пула участников.",
            ));
        }
    };
    if let Some(days) = body.active_days
        && !(1..=365).contains(&days)
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid_active_days",
            "Окно активности должно быть от 1 до 365 дней.",
        ));
    }
    let timezone = body.timezone.as_deref().map(str::trim);
    if let Some(tz) = timezone
        && (tz.is_empty() || tz.len() > 64)
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid_timezone",
            "Неизвестный часовой пояс. Укажите зону IANA, например Europe/Moscow.",
        ));
    }

    let pool = rt.state.db.pool();
    let mut audit: Vec<String> = Vec::new();

    // Timezone goes first: it is the only field that can still be rejected here.
    if let Some(tz) = timezone {
        let saved = db_daily::set_timezone(pool, chat_id, tz)
            .await
            .map_err(|err| db_failure(chat_id, "daily timezone", err))?;
        let Some(saved) = saved else {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "invalid_timezone",
                "Неизвестный часовой пояс. Укажите зону IANA, например Europe/Moscow.",
            ));
        };
        crate::webapp::middleware::invalidate_chat_timezone_cache(chat_id).await;
        rt.heatmap_cache.invalidate(&chat_id).await;
        audit.push(format!("Часовой пояс игр дня: {}", saved.timezone));
    }

    if new_mode.is_some() || body.active_days.is_some() {
        let mode = match new_mode {
            Some(mode) => mode,
            None => {
                db_daily::get_settings(pool, chat_id)
                    .await
                    .map_err(|err| db_failure(chat_id, "daily settings", err))?
                    .pool_mode
            }
        };
        let saved = db_daily::set_pool_mode(pool, chat_id, mode, body.active_days)
            .await
            .map_err(|err| db_failure(chat_id, "daily pool mode", err))?;
        if body.pool_mode.is_some() {
            audit.push(format!(
                "Пул игр дня: {}",
                pool_mode_label(&saved.pool_mode)
            ));
        }
        if body.active_days.is_some() {
            audit.push(format!(
                "Окно активности игр дня: {} дн.",
                saved.active_days
            ));
        }
    }

    if let Some(v) = body.sticker_enabled {
        db_daily::set_sticker_enabled(pool, chat_id, v)
            .await
            .map_err(|err| db_failure(chat_id, "daily sticker", err))?;
        audit.push(format!("Стикер-значок игр дня: {}", on_off(v)));
    }
    if let Some(v) = body.pidor_enabled {
        db_daily::set_game_enabled(pool, chat_id, DailyGameKind::Pidor, v)
            .await
            .map_err(|err| db_failure(chat_id, "daily pidor toggle", err))?;
        audit.push(format!("Игра «Пидор дня»: {}", on_off_f(v)));
    }
    if let Some(v) = body.human_enabled {
        db_daily::set_game_enabled(pool, chat_id, DailyGameKind::Human, v)
            .await
            .map_err(|err| db_failure(chat_id, "daily human toggle", err))?;
        audit.push(format!("Игра «Человек дня»: {}", on_off_f(v)));
    }

    rt.state.chat_settings().invalidate_chat(chat_id);
    for line in audit {
        crate::bot::dm_settings::record_audit_change(&rt.bot, &rt.state, chat_id, false, line)
            .await;
    }

    let settings = db_daily::get_settings(pool, chat_id)
        .await
        .map_err(|err| db_failure(chat_id, "daily settings", err))?;
    Ok(Json(json!({
        "ok": true,
        "daily_settings": daily_settings_json(&settings),
    })))
}

#[cfg(not(feature = "daily"))]
async fn patch_admin_daily_handler(
    user: VerifiedWebAppUser,
    Path(chat_id): Path<i64>,
    State(rt): State<Arc<WebAppRuntime>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    verify_chat_admin_fresh(&rt, chat_id, user.user.id).await?;
    Err(feature_disabled())
}

#[cfg(feature = "quotes")]
#[derive(Deserialize)]
struct PatchQuoteSettings {
    reset: Option<bool>,
    output_format: Option<String>,
    bubble_style: Option<String>,
    backdrop_style: Option<String>,
    partial_quote_mode: Option<String>,
    include_reply: Option<bool>,
    include_media: Option<bool>,
    smart_crop: Option<bool>,
    show_role_badge: Option<bool>,
    show_topic_badge: Option<bool>,
    sticker_emoji: Option<String>,
}

#[cfg(feature = "quotes")]
async fn patch_admin_quotes_handler(
    user: VerifiedWebAppUser,
    Path(chat_id): Path<i64>,
    State(rt): State<Arc<WebAppRuntime>>,
    Json(body): Json<PatchQuoteSettings>,
) -> Result<Json<serde_json::Value>, ApiError> {
    use crate::db::quotes::{QuoteSettings, QuoteSettingsPatch};

    verify_chat_admin_fresh(&rt, chat_id, user.user.id).await?;
    let default_scale = quote_default_scale(&rt);
    let mut audit: Vec<String> = Vec::new();

    let changes = if body.reset == Some(true) {
        // Reset goes through the same patch so `scale` and `active_pack_id` survive.
        let defaults = QuoteSettings::default_for(chat_id, default_scale);
        audit.push("Настройки цитат сброшены к стандартным".to_owned());
        QuoteSettingsPatch {
            output_format: Some(defaults.output_format),
            bubble_style: Some(defaults.bubble_style),
            backdrop_style: Some(defaults.backdrop_style),
            partial_quote_mode: Some(defaults.partial_quote_mode),
            include_reply: Some(defaults.include_reply),
            include_media: Some(defaults.include_media),
            smart_crop: Some(defaults.smart_crop),
            show_role_badge: Some(defaults.show_role_badge),
            show_topic_badge: Some(defaults.show_topic_badge),
            sticker_emoji: Some(defaults.sticker_emoji),
            ..QuoteSettingsPatch::default()
        }
    } else {
        check_quote_choice(
            body.output_format.as_deref(),
            QUOTE_OUTPUT_FORMATS,
            "invalid_output_format",
            "Недопустимый формат цитаты.",
        )?;
        check_quote_choice(
            body.bubble_style.as_deref(),
            QUOTE_BUBBLE_STYLES,
            "invalid_bubble_style",
            "Недопустимый стиль пузыря.",
        )?;
        check_quote_choice(
            body.backdrop_style.as_deref(),
            QUOTE_BACKDROP_STYLES,
            "invalid_backdrop_style",
            "Недопустимый фон цитаты.",
        )?;
        check_quote_choice(
            body.partial_quote_mode.as_deref(),
            QUOTE_PARTIAL_MODES,
            "invalid_partial_quote_mode",
            "Недопустимый режим частичной цитаты.",
        )?;
        let sticker_emoji = body
            .sticker_emoji
            .as_deref()
            .map(str::trim)
            .map(str::to_owned);
        if let Some(emoji) = sticker_emoji.as_deref()
            && !is_plausible_emoji(emoji)
        {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "invalid_sticker_emoji",
                "Укажите один эмодзи для стикера.",
            ));
        }

        if let Some(v) = &body.output_format {
            audit.push(format!("Цитаты, формат: {v}"));
        }
        if let Some(v) = &body.bubble_style {
            audit.push(format!("Цитаты, стиль пузыря: {v}"));
        }
        if let Some(v) = &body.backdrop_style {
            audit.push(format!("Цитаты, фон: {v}"));
        }
        if let Some(v) = &body.partial_quote_mode {
            audit.push(format!("Цитаты, частичная цитата: {v}"));
        }
        if let Some(v) = body.include_reply {
            audit.push(format!("Цитаты, показ ответа: {}", on_off(v)));
        }
        if let Some(v) = body.include_media {
            audit.push(format!("Цитаты, медиа: {}", on_off_p(v)));
        }
        if let Some(v) = body.smart_crop {
            audit.push(format!("Цитаты, умная обрезка: {}", on_off_f(v)));
        }
        if let Some(v) = body.show_role_badge {
            audit.push(format!("Цитаты, значок роли: {}", on_off(v)));
        }
        if let Some(v) = body.show_topic_badge {
            audit.push(format!("Цитаты, значок темы: {}", on_off(v)));
        }
        if let Some(v) = &sticker_emoji {
            audit.push(format!("Цитаты, эмодзи стикера: {v}"));
        }
        if audit.is_empty() {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "empty_patch",
                "Нет изменений.",
            ));
        }

        QuoteSettingsPatch {
            output_format: body.output_format,
            bubble_style: body.bubble_style,
            backdrop_style: body.backdrop_style,
            partial_quote_mode: body.partial_quote_mode,
            include_reply: body.include_reply,
            include_media: body.include_media,
            smart_crop: body.smart_crop,
            show_role_badge: body.show_role_badge,
            show_topic_badge: body.show_topic_badge,
            sticker_emoji,
            ..QuoteSettingsPatch::default()
        }
    };

    let saved =
        crate::db::quotes::patch_settings(rt.state.db.pool(), chat_id, default_scale, &changes)
            .await
            .map_err(|err| db_failure(chat_id, "quote settings patch", err))?;

    for line in audit {
        crate::bot::dm_settings::record_audit_change(&rt.bot, &rt.state, chat_id, false, line)
            .await;
    }

    Ok(Json(json!({
        "ok": true,
        "quote_settings": quote_settings_json(&saved),
    })))
}

#[cfg(not(feature = "quotes"))]
async fn patch_admin_quotes_handler(
    user: VerifiedWebAppUser,
    Path(chat_id): Path<i64>,
    State(rt): State<Arc<WebAppRuntime>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    verify_chat_admin_fresh(&rt, chat_id, user.user.id).await?;
    Err(feature_disabled())
}

#[cfg(feature = "reputation")]
#[derive(Deserialize)]
struct RepTriggersPayload {
    #[serde(default)]
    is_emoji: bool,
    /// `1` or `-1`. May be omitted only for `op = "reset"` (full reset to defaults).
    #[serde(default)]
    delta: Option<i16>,
    op: String,
    #[serde(default)]
    items: Vec<String>,
}

#[cfg(feature = "reputation")]
const REP_TRIGGER_BATCH_LIMIT: usize = 50;

#[cfg(feature = "reputation")]
async fn rep_triggers_handler(
    user: VerifiedWebAppUser,
    Path(chat_id): Path<i64>,
    State(rt): State<Arc<WebAppRuntime>>,
    Json(body): Json<RepTriggersPayload>,
) -> Result<Json<serde_json::Value>, ApiError> {
    use crate::db::rep::TriggerEditOp;

    verify_chat_admin_fresh(&rt, chat_id, user.user.id).await?;

    let invalid_delta = || {
        api_error(
            StatusCode::BAD_REQUEST,
            "invalid_delta",
            "Знак триггера должен быть 1 или -1.",
        )
    };
    let delta: Option<i32> = match body.delta {
        None => None,
        Some(1) => Some(1),
        Some(-1) => Some(-1),
        Some(_) => return Err(invalid_delta()),
    };
    let pool = rt.state.db.pool();

    let (triggers, audit_line) = if body.op == "reset" {
        let triggers = crate::db::rep::reset_chat_triggers(pool, chat_id, delta)
            .await
            .map_err(|err| db_failure(chat_id, "rep triggers reset", err))?;
        let scope = match delta {
            None => "все списки",
            Some(d) if d > 0 => "плюсы",
            Some(_) => "минусы",
        };
        (triggers, format!("Триггеры репутации сброшены: {scope}"))
    } else {
        let (op, verb) = match body.op.as_str() {
            "add" => (TriggerEditOp::Add, "добавлено"),
            "remove" => (TriggerEditOp::Remove, "убрано"),
            "set" => (TriggerEditOp::Set, "список заменен"),
            _ => {
                return Err(api_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_op",
                    "Неизвестная операция.",
                ));
            }
        };
        let Some(delta) = delta else {
            return Err(invalid_delta());
        };
        if body.items.len() > REP_TRIGGER_BATCH_LIMIT {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "too_many_items",
                "За один раз можно передать не больше 50 элементов.",
            ));
        }
        let mut items: Vec<String> = Vec::new();
        for raw in &body.items {
            let item = raw.trim();
            if item.is_empty() {
                continue;
            }
            let valid = if body.is_emoji {
                is_plausible_emoji(item)
            } else {
                is_plausible_trigger_word(item)
            };
            if !valid {
                return Err(api_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_item",
                    if body.is_emoji {
                        "Допустимы только эмодзи."
                    } else {
                        "Слово-триггер должно быть не длиннее 32 символов и без запятых."
                    },
                ));
            }
            items.push(item.to_owned());
        }
        if items.is_empty() {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "empty_items",
                "Список пуст.",
            ));
        }
        let triggers =
            crate::db::rep::edit_chat_triggers(pool, chat_id, body.is_emoji, delta, op, &items)
                .await
                .map_err(|err| db_failure(chat_id, "rep triggers edit", err))?;
        let kind = if body.is_emoji {
            "эмодзи"
        } else {
            "слова"
        };
        let sign = if delta > 0 {
            "за плюс"
        } else {
            "за минус"
        };
        // Counts only: admin-provided text never reaches the chat notice.
        (
            triggers,
            format!(
                "Триггеры репутации ({kind} {sign}): {verb}, элементов: {}",
                items.len()
            ),
        )
    };

    refresh_rep_triggers_cache(&rt, chat_id, &triggers);
    crate::bot::dm_settings::record_audit_change(&rt.bot, &rt.state, chat_id, false, audit_line)
        .await;

    Ok(Json(json!({
        "ok": true,
        "rep_triggers": rep_triggers_json(&triggers),
    })))
}

#[cfg(not(feature = "reputation"))]
async fn rep_triggers_handler(
    user: VerifiedWebAppUser,
    Path(chat_id): Path<i64>,
    State(rt): State<Arc<WebAppRuntime>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    verify_chat_admin_fresh(&rt, chat_id, user.user.id).await?;
    Err(feature_disabled())
}

const WORDS_DICT_BATCH_LIMIT: usize = 100;
const WORD_DICT_MAX_CHARS: usize = 48;

#[derive(Deserialize)]
struct WordsDictPayload {
    category: String,
    action: String,
    words: Vec<String>,
}

async fn words_dict_handler(
    user: VerifiedWebAppUser,
    Path(chat_id): Path<i64>,
    State(rt): State<Arc<WebAppRuntime>>,
    Json(body): Json<WordsDictPayload>,
) -> Result<Json<serde_json::Value>, ApiError> {
    verify_chat_admin_fresh(&rt, chat_id, user.user.id).await?;

    let (category, category_label) = match body.category.as_str() {
        "slang" => ("slang", "Сленг"),
        "toxic" => ("toxic", "Токсик"),
        _ => {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "invalid_category",
                "Неизвестная категория словаря.",
            ));
        }
    };
    let is_add = match body.action.as_str() {
        "add" => true,
        "del" => false,
        _ => {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "invalid_action",
                "Неизвестное действие.",
            ));
        }
    };
    if body.words.len() > WORDS_DICT_BATCH_LIMIT {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "too_many_words",
            "За один раз можно передать не больше 100 слов.",
        ));
    }

    let mut words: Vec<String> = Vec::new();
    for raw in &body.words {
        if let Some(word) = normalize_dict_word(raw)
            && !words.contains(&word)
        {
            words.push(word);
        }
        // Deletion also tries the stored form as is, so legacy rows stay removable.
        if !is_add {
            let exact = raw.trim();
            if !exact.is_empty()
                && exact.chars().count() <= WORD_DICT_MAX_CHARS
                && !words.iter().any(|w| w == exact)
            {
                words.push(exact.to_owned());
            }
        }
    }
    if words.is_empty() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "empty_words",
            "Не найдено ни одного подходящего слова.",
        ));
    }

    let pool = rt.state.db.pool();
    let mut tx = pool
        .begin()
        .await
        .map_err(|err| db_failure(chat_id, "words dict begin", err))?;
    // Lock the chat row so concurrent additions cannot exceed the 100-word per-category cap.
    let affected = if is_add {
        sqlx::query_scalar::<_, i64>(
            "SELECT chat_id FROM chats WHERE chat_id = $1 FOR NO KEY UPDATE",
        )
        .bind(chat_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|err| db_failure(chat_id, "words dict lock", err))?;
        let existing_cnt: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)::BIGINT FROM chat_word_dictionaries WHERE chat_id = $1 AND category = $2",
        )
        .bind(chat_id)
        .bind(category)
        .fetch_one(&mut *tx)
        .await
        .map_err(|err| db_failure(chat_id, "words dict count", err))?;
        let room = (WORDS_DICT_BATCH_LIMIT as i64 - existing_cnt).max(0) as usize;
        if room == 0 {
            let _ = tx.rollback().await;
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "dict_limit_reached",
                "Достигнут лимит в 100 своих слов для этой категории.",
            ));
        }
        let existing_words: Vec<String> = sqlx::query_scalar(
            "SELECT word FROM chat_word_dictionaries WHERE chat_id = $1 AND category = $2",
        )
        .bind(chat_id)
        .bind(category)
        .fetch_all(&mut *tx)
        .await
        .map_err(|err| db_failure(chat_id, "words dict existing", err))?;
        let to_insert: Vec<String> = words
            .iter()
            .filter(|w| !existing_words.contains(w))
            .take(room)
            .cloned()
            .collect();
        if to_insert.is_empty() {
            0
        } else {
            sqlx::query(
                "INSERT INTO chat_word_dictionaries (chat_id, category, word, added_by)
                 SELECT $1, $2, t.w, $4 FROM UNNEST($3::TEXT[]) AS t(w)
                 ON CONFLICT (chat_id, category, word) DO NOTHING",
            )
            .bind(chat_id)
            .bind(category)
            .bind(&to_insert)
            .bind(user.user.id)
            .execute(&mut *tx)
            .await
            .map_err(|err| db_failure(chat_id, "words dict write", err))?
            .rows_affected()
        }
    } else {
        sqlx::query(
            "DELETE FROM chat_word_dictionaries
             WHERE chat_id = $1 AND category = $2 AND word = ANY($3::TEXT[])",
        )
        .bind(chat_id)
        .bind(category)
        .bind(&words)
        .execute(&mut *tx)
        .await
        .map_err(|err| db_failure(chat_id, "words dict write", err))?
        .rows_affected()
    };

    tx.commit()
        .await
        .map_err(|err| db_failure(chat_id, "words dict commit", err))?;

    rt.state.chat_settings().invalidate_chat(chat_id);

    if affected > 0 {
        let verb = if is_add {
            "добавлено"
        } else {
            "удалено"
        };
        crate::bot::dm_settings::record_audit_change(
            &rt.bot,
            &rt.state,
            chat_id,
            false,
            format!("Свой словарь «{category_label}»: {verb} слов: {affected}"),
        )
        .await;
    }

    let word_dicts = load_word_dicts(pool, chat_id).await?;
    Ok(Json(json!({
        "ok": true,
        "affected": affected,
        "word_dicts": word_dicts,
    })))
}

#[derive(Debug, Default, Deserialize)]
struct PurgeArchivePayload {
    #[serde(default)]
    confirm: Option<bool>,
}

async fn purge_archive_handler(
    user: VerifiedWebAppUser,
    Path(chat_id): Path<i64>,
    State(rt): State<Arc<WebAppRuntime>>,
    payload: Option<Json<PurgeArchivePayload>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    verify_chat_admin_fresh(&rt, chat_id, user.user.id).await?;
    if payload.and_then(|Json(p)| p.confirm) != Some(true) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "confirm_required",
            "Подтвердите очистку архива текстов.",
        ));
    }

    let rt = rt.clone();
    let redacted = tokio::spawn(async move {
        let redacted = crate::db::archive::redact_chat_texts(rt.state.db.pool(), chat_id)
            .await
            .map_err(|err| db_failure(chat_id, "purge archive", err))?;

        crate::bot::dm_settings::record_audit_change(
            &rt.bot,
            &rt.state,
            chat_id,
            true,
            "Архив текстов чата очищен администратором".to_owned(),
        )
        .await;
        Ok::<_, ApiError>(redacted)
    })
    .await
    .map_err(|err| {
        tracing::error!(chat_id, error = %err, "purge archive task failed");
        api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "task_failed",
            "Не удалось очистить архив.",
        )
    })??;

    Ok(Json(json!({ "ok": true, "redacted": redacted })))
}

#[cfg(feature = "quotes")]
const QUOTE_OUTPUT_FORMATS: &[&str] = &["webp", "img"];
#[cfg(feature = "quotes")]
const QUOTE_BUBBLE_STYLES: &[&str] = &["glass", "classic"];
#[cfg(feature = "quotes")]
const QUOTE_BACKDROP_STYLES: &[&str] = &["aurora", "mesh", "doodle"];
#[cfg(feature = "quotes")]
const QUOTE_PARTIAL_MODES: &[&str] = &["framed", "plain", "off"];

#[cfg(feature = "quotes")]
fn quote_default_scale(rt: &WebAppRuntime) -> f32 {
    rt.state.cfg.quotes.default_scale
}

async fn effective_global_cooldown_secs(rt: &WebAppRuntime, chat_id: i64) -> u64 {
    let chat_cd = rt.state.chat_settings().chat_cooldowns(chat_id).await.ok();
    chat_cd
        .as_deref()
        .and_then(|cd| cd.global_secs)
        .unwrap_or(rt.state.cfg.cooldowns.global_secs)
}

async fn apply_global_cooldown(
    rt: &WebAppRuntime,
    chat_id: i64,
    secs: i32,
) -> Result<(), ApiError> {
    let updated = crate::db::cooldowns::update_chat_cooldowns(rt.state.db.pool(), chat_id, |s| {
        s.global_secs = Some(secs.max(0) as u64)
    })
    .await
    .map_err(|err| db_failure(chat_id, "chat cooldowns", err))?;
    rt.state.chat_cooldowns.insert(chat_id, Arc::new(updated));
    rt.state.command_cooldowns.clear_chat(chat_id);
    Ok(())
}

#[cfg(feature = "reputation")]
fn refresh_rep_triggers_cache(
    rt: &WebAppRuntime,
    chat_id: i64,
    triggers: &crate::db::rep::ChatRepTriggers,
) {
    rt.state
        .rep_triggers
        .insert(chat_id, Arc::new(triggers.clone()));
}

fn normalize_dict_word(raw: &str) -> Option<String> {
    crate::features::word_categories::normalize_word(raw)
}

#[cfg(all(test, any(feature = "quotes", feature = "reputation")))]
mod admin_helper_tests {
    use super::is_plausible_emoji;

    #[test]
    fn emoji_guard_accepts_emoji_and_rejects_text() {
        for ok in [
            "👍",
            "👍🏽",
            "❤️",
            "👨‍💻",
            "🇷🇺",
            "1\u{FE0F}\u{20E3}",
            "#\u{FE0F}\u{20E3}",
        ] {
            assert!(is_plausible_emoji(ok), "{ok}");
        }
        for bad in [
            "",
            "ok",
            "1",
            "<b>",
            "🔥 🔥",
            "🔥❤️",
            "»",
            "я\u{1F3FD}",
            "»\u{1F3FD}",
            "\u{1F3FD}",
            "🇷",
            "\u{200B}",
            "🔥 ❤️",
        ] {
            assert!(!is_plausible_emoji(bad), "{bad}");
        }
    }
}

#[cfg(all(test, feature = "daily"))]
mod tests {
    use super::scheduled_roll_response;
    use crate::bot::handlers::daily_games::ScheduledRollOutcome;

    #[test]
    fn published() {
        let (published, reason, message) = scheduled_roll_response(ScheduledRollOutcome::Published);
        assert!(published);
        assert_eq!(reason, "published");
        assert_eq!(message, "Розыгрыш опубликован в чат.");
    }

    #[test]
    fn already_rolled() {
        let (published, reason, message) =
            scheduled_roll_response(ScheduledRollOutcome::AlreadyRolled);
        assert!(!published);
        assert_eq!(reason, "already_rolled");
        assert_eq!(message, "Сегодня этот розыгрыш уже проведен.");
    }

    #[test]
    fn in_progress() {
        let (published, reason, message) =
            scheduled_roll_response(ScheduledRollOutcome::InProgress);
        assert!(!published);
        assert_eq!(reason, "in_progress");
        assert_eq!(message, "Розыгрыш уже выполняется.");
    }

    #[test]
    fn disabled() {
        let (published, reason, message) = scheduled_roll_response(ScheduledRollOutcome::Disabled);
        assert!(!published);
        assert_eq!(reason, "disabled");
        assert_eq!(message, "Розыгрыш отключен в настройках чата.");
    }

    #[test]
    fn not_enough_players() {
        let (published, reason, message) =
            scheduled_roll_response(ScheduledRollOutcome::NotEnoughPlayers);
        assert!(!published);
        assert_eq!(reason, "not_enough_players");
        assert_eq!(
            message,
            "Недостаточно участников для розыгрыша (нужно минимум 2). Запишитесь во вкладке «Игры»."
        );
    }

    #[test]
    fn transient_error() {
        let (published, reason, message) =
            scheduled_roll_response(ScheduledRollOutcome::TransientError);
        assert!(!published);
        assert_eq!(reason, "transient_error");
        assert_eq!(message, "Временная ошибка, попробуйте позже.");
    }
}
