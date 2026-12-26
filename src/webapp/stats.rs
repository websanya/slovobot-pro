use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use image::RgbaImage;
use rand::RngExt;
use serde::Deserialize;
use serde_json::json;
use teloxide::payloads::SavePreparedInlineMessageSetters;
use teloxide::prelude::*;
use teloxide::types::{
    InlineKeyboardButton, InlineKeyboardMarkup, InlineQueryResult, InlineQueryResultArticle,
    InlineQueryResultCachedSticker, InlineQueryResultPhoto, InputMessageContent,
    InputMessageContentText, ParseMode, UserId,
};
use tracing::warn;

use crate::bot::avatar::fetch_user_avatar;
use crate::bot::modules::FeatureModule;
use crate::db::stats::{self as db_stats, StatsPeriod};
use crate::features::achievements::{ACHIEVEMENTS, find_achievement};
use crate::features::text::{capitalize_first, escape_html, format_number, plural_ru};
use crate::render::StatCardInput;
use crate::webapp::auth::LaunchTab;
use crate::webapp::build_direct_link;
use crate::webapp::middleware::{
    ApiError, VerifiedWebAppUser, WebAppRuntime, api_error, require_module, resolve_chat_timezone,
    verify_chat_member,
};

#[derive(Debug, Deserialize)]
pub struct ChatPeriodQuery {
    pub chat_id: i64,
    #[serde(default)]
    pub period: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ChatOnlyQuery {
    pub chat_id: i64,
}

#[derive(Debug, Deserialize)]
pub struct MeCardQuery {
    pub chat_id: i64,
    #[serde(default)]
    pub show_chat_title: Option<bool>,
    #[serde(default)]
    pub show_messages: Option<bool>,
    #[serde(default)]
    pub show_lexicon: Option<bool>,
    #[serde(default)]
    pub show_top_words: Option<bool>,
    #[serde(default)]
    pub show_reputation: Option<bool>,
    #[serde(default)]
    pub show_achievements: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct ShareMeRequest {
    pub chat_id: i64,
    #[serde(default)]
    pub show_chat_title: Option<bool>,
    #[serde(default)]
    pub show_messages: Option<bool>,
    #[serde(default)]
    pub show_lexicon: Option<bool>,
    #[serde(default)]
    pub show_top_words: Option<bool>,
    #[serde(default)]
    pub show_reputation: Option<bool>,
    #[serde(default)]
    pub show_achievements: Option<bool>,
}

#[derive(Debug, sqlx::FromRow)]
struct RepRankRow {
    display_name: String,
    balance: i64,
}

#[derive(Debug, sqlx::FromRow)]
struct HeatmapCell {
    dow: i32,
    hour: i32,
    cnt: i64,
}

pub fn stats_routes() -> axum::Router<Arc<WebAppRuntime>> {
    axum::Router::new()
        .route("/api/v1/stats/overview", get(overview_handler))
        .route("/api/v1/stats/heatmap", get(heatmap_handler))
        .route("/api/v1/stats/me", get(me_handler))
        .route("/api/v1/stats/me/card", get(me_card_handler))
        .route("/api/v1/stats/me/share", post(me_share_handler))
        .route("/api/v1/share-cards/{key}", get(share_card_handler))
        .route("/api/v1/stats/categories", get(categories_handler))
        .route("/api/v1/quotes/search", get(quotes_search_handler))
        .route("/api/v1/quotes/share", post(quotes_share_handler))
}

async fn overview_handler(
    user: VerifiedWebAppUser,
    Query(query): Query<ChatPeriodQuery>,
    State(rt): State<Arc<WebAppRuntime>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    verify_chat_member(&rt, query.chat_id, user.user.id).await?;
    let mods = require_module(&rt, query.chat_id, FeatureModule::Stats).await?;
    let period = query
        .period
        .as_deref()
        .and_then(StatsPeriod::from_code)
        .unwrap_or(StatsPeriod::Days30);
    let pool = rt.state.db.pool();

    let summary = db_stats::get_chat_stats_for_period(pool, query.chat_id, period, None)
        .await
        .map_err(|err| {
            warn!(chat_id = query.chat_id, error = %err, "webapp stats overview failed");
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "Не удалось загрузить статистику чата.",
            )
        })?;

    let top_members = db_stats::get_chat_top_members(pool, query.chat_id, period, 15)
        .await
        .unwrap_or_default();
    let top_words = db_stats::get_chat_top_words_for_period(
        pool,
        query.chat_id,
        period,
        rt.state.cfg.analytics.min_word_len,
        20,
    )
    .await
    .unwrap_or_default();
    let rep_top: Vec<RepRankRow> = if mods.is_enabled(FeatureModule::Reputation) {
        sqlx::query_as(
            r#"
            SELECT
                COALESCE(NULLIF(TRIM(CONCAT_WS(' ', u.first_name, u.last_name)), ''), '@' || u.username, 'Участник') AS display_name,
                rb.balance
            FROM rep_balances rb
            JOIN users u ON u.user_id = rb.user_id
            WHERE rb.chat_id = $1 AND rb.balance > 0
            ORDER BY rb.balance DESC, u.updated_at ASC, u.user_id ASC
            LIMIT 10
            "#,
        )
        .bind(query.chat_id)
        .fetch_all(pool)
        .await
        .unwrap_or_default()
    } else {
        Vec::new()
    };

    Ok(Json(json!({
        "period": period.as_code(),
        "summary": {
            "title": summary.title,
            "total_messages": summary.total_messages,
            "stickers": summary.stickers,
            "gifs": summary.gifs,
            "videos": summary.videos,
            "photos": summary.photos,
            "voices": summary.voices,
            "files": summary.files,
            "tracking_days": summary.tracking_days,
        },
        "top_members": top_members.into_iter().enumerate().map(|(i, m)| json!({
            "rank": i + 1,
            "name": m.display_name,
            "messages": m.msg_count,
        })).collect::<Vec<_>>(),
        "top_words": top_words.into_iter().map(|w| json!({
            "word": w.word,
            "count": w.cnt,
        })).collect::<Vec<_>>(),
        "reputation_top": rep_top.into_iter().enumerate().map(|(i, r)| json!({
            "rank": i + 1,
            "name": r.display_name,
            "balance": r.balance,
        })).collect::<Vec<_>>(),
    })))
}

async fn heatmap_handler(
    user: VerifiedWebAppUser,
    Query(query): Query<ChatOnlyQuery>,
    State(rt): State<Arc<WebAppRuntime>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    verify_chat_member(&rt, query.chat_id, user.user.id).await?;
    require_module(&rt, query.chat_id, FeatureModule::Stats).await?;
    if let Some(cached) = rt.heatmap_cache.get(&query.chat_id).await {
        return Ok(Json(cached));
    }
    let pool = rt.state.db.pool();

    let tz = resolve_chat_timezone(pool, query.chat_id).await;

    let cells: Vec<HeatmapCell> = sqlx::query_as(
        r#"
        SELECT
            ((EXTRACT(ISODOW FROM (created_at AT TIME ZONE $2))::INT) - 1) AS dow,
            EXTRACT(HOUR FROM (created_at AT TIME ZONE $2))::INT AS hour,
            COUNT(*)::BIGINT AS cnt
        FROM messages
        WHERE chat_id = $1
          AND created_at >= NOW() - INTERVAL '90 days'
        GROUP BY 1, 2
        "#,
    )
    .bind(query.chat_id)
    .bind(&tz)
    .fetch_all(pool)
    .await
    .map_err(|err| {
        warn!(chat_id = query.chat_id, error = %err, "webapp heatmap query failed");
        api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            "Не удалось построить тепловую карту.",
        )
    })?;

    let mut grid = [[0i64; 24]; 7];
    let mut max_val = 0i64;
    for cell in cells {
        if (0..7).contains(&cell.dow) && (0..24).contains(&cell.hour) {
            grid[cell.dow as usize][cell.hour as usize] = cell.cnt;
            if cell.cnt > max_val {
                max_val = cell.cnt;
            }
        }
    }

    let payload = json!({
        "timezone": tz,
        "days_window": 90,
        "max": max_val,
        "grid": grid,
    });
    rt.heatmap_cache
        .insert(query.chat_id, payload.clone())
        .await;
    Ok(Json(payload))
}

async fn me_handler(
    user: VerifiedWebAppUser,
    Query(query): Query<ChatOnlyQuery>,
    State(rt): State<Arc<WebAppRuntime>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    verify_chat_member(&rt, query.chat_id, user.user.id).await?;
    require_module(&rt, query.chat_id, FeatureModule::Stats).await?;
    let pool = rt.state.db.pool();

    let stat = db_stats::get_user_chat_stats(pool, query.chat_id, user.user.id)
        .await
        .map_err(|_| {
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "Не удалось загрузить вашу статистику.",
            )
        })?;
    let rep_balance: i64 = sqlx::query_scalar(
        "SELECT COALESCE((SELECT balance FROM rep_balances WHERE chat_id = $1 AND user_id = $2), 0)",
    )
    .bind(query.chat_id)
    .bind(user.user.id)
    .fetch_one(pool)
    .await
    .unwrap_or(0);

    let Some(s) = stat else {
        return Ok(Json(json!({
            "has_data": false,
            "reputation": rep_balance,
        })));
    };

    let share_pct = if s.chat_messages > 0 {
        (s.user_messages as f64 / s.chat_messages as f64) * 100.0
    } else {
        0.0
    };

    Ok(Json(json!({
        "has_data": true,
        "messages": s.user_messages,
        "chat_messages": s.chat_messages,
        "share_pct": (share_pct * 10.0).round() / 10.0,
        "lexicon_size": s.lexicon_size,
        "reputation": rep_balance,
        "media": {
            "stickers": s.stickers,
            "photos": s.photos,
            "gifs": s.gifs,
            "videos": s.videos,
            "voices": s.voices,
            "files": s.files,
        },
        "top_words": s.top_words.into_iter().map(|w| json!({
            "word": w.word,
            "count": w.cnt,
        })).collect::<Vec<_>>(),
        "card_url": format!("/api/v1/stats/me/card?chat_id={}", query.chat_id),
    })))
}

/// Strict key format: exactly 32 lowercase hex chars plus `.jpg` (36 total).
fn is_valid_card_key(key: &str) -> bool {
    let Some(rest) = key.strip_suffix(".jpg") else {
        return false;
    };
    rest.len() == 32
        && rest
            .bytes()
            .all(|b| (b'a'..=b'f').contains(&b) || b.is_ascii_digit())
}

async fn share_card_handler(
    Path(key): Path<String>,
    State(rt): State<Arc<WebAppRuntime>>,
) -> Response {
    if !is_valid_card_key(&key) {
        return (StatusCode::NOT_FOUND, "Not Found").into_response();
    }
    match rt.shared_cards.get(&key) {
        Some(jpeg) => {
            let mut resp = (StatusCode::OK, jpeg).into_response();
            resp.headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
            resp.headers_mut().insert(
                CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=300"),
            );
            resp
        }
        None => (StatusCode::NOT_FOUND, "Not Found").into_response(),
    }
}

fn is_loopback_host(url: &url::Url) -> bool {
    matches!(
        url.host_str(),
        Some("127.0.0.1") | Some("localhost") | Some("::1") | Some("[::1]")
    )
}

fn is_loopback_url(raw: &str) -> bool {
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https") && is_loopback_host(&url)
}

fn is_loopback_http_url(raw: &str) -> bool {
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    url.scheme() == "http" && is_loopback_host(&url)
}

/// Public base URL for share-card photos, or `None` to fall back to `InlineQueryResultArticle`.
fn resolved_share_photo_base(cfg: &crate::config::AppConfig) -> Option<String> {
    let base = cfg
        .webapp
        .public_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .trim_end_matches('/');
    let Ok(parsed) = url::Url::parse(base) else {
        return None;
    };
    if parsed.scheme() == "https" && !is_loopback_host(&parsed) {
        return Some(base.to_owned());
    }
    // Allow loopback HTTP strictly when targeting a loopback/mock Telegram API server.
    if is_loopback_http_url(base) && cfg.telegram.api_url.as_deref().is_some_and(is_loopback_url) {
        return Some(base.to_owned());
    }
    None
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_owned()
    } else {
        s.chars().take(max_chars).collect()
    }
}

fn strip_simple_b_tags(s: &str) -> String {
    s.replace("<b>", "").replace("</b>", "")
}

type CardFieldSelection = (
    Option<bool>,
    Option<bool>,
    Option<bool>,
    Option<bool>,
    Option<bool>,
    Option<bool>,
);

async fn build_personal_card_data(
    pool: &sqlx::PgPool,
    chat_id: i64,
    uid: i64,
    display_name: String,
    avatar_rgba: Option<Arc<RgbaImage>>,
    preview: bool,
    sel: CardFieldSelection,
) -> Result<(StatCardInput, String), ApiError> {
    let (q_title, q_messages, q_lexicon, q_words, q_rep, q_ach) = sel;

    let chat_row: Option<(Option<String>, bool, bool)> = sqlx::query_as(
        "SELECT title, archive_texts, module_reputation FROM chats WHERE chat_id = $1",
    )
    .bind(chat_id)
    .fetch_optional(pool)
    .await
    .map_err(|err| {
        warn!(chat_id, error = %err, "personal card chat lookup failed");
        api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            "Не удалось загрузить данные чата.",
        )
    })?;
    let (chat_title, archive_texts, rep_enabled) = match chat_row {
        Some((t, arch, rep)) => (
            t.filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "Групповой чат".to_owned()),
            arch,
            rep,
        ),
        None => ("Групповой чат".to_owned(), false, false),
    };

    let show_chat_title = q_title.unwrap_or(preview);
    let show_messages = q_messages.unwrap_or(true);
    let show_lexicon = q_lexicon.unwrap_or(true);
    let mut show_top_words = q_words.unwrap_or(preview);
    let show_reputation = q_rep.unwrap_or(true) && rep_enabled;
    let show_achievements = q_ach.unwrap_or(true);

    if !archive_texts {
        show_top_words = false;
    }

    if !(show_messages || show_lexicon || show_top_words || show_reputation || show_achievements) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "no_fields_selected",
            "Выберите хотя бы один показатель для карточки.",
        ));
    }

    let stat = db_stats::get_user_chat_stats(pool, chat_id, uid)
        .await
        .map_err(|err| {
            warn!(chat_id, error = %err, "personal card stats query failed");
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "Не удалось загрузить статистику.",
            )
        })?;

    let stat = match stat {
        Some(s) => Some(s),
        None if show_reputation || show_achievements => None,
        None => {
            return Err(api_error(
                StatusCode::NOT_FOUND,
                "no_stats",
                "Пока недостаточно данных для карточки.",
            ));
        }
    };

    let share_pct = stat
        .as_ref()
        .map(|s| {
            if s.chat_messages > 0 {
                (s.user_messages as f64 / s.chat_messages as f64) * 100.0
            } else {
                0.0
            }
        })
        .unwrap_or(0.0);

    let rep_balance: i64 = if show_reputation {
        sqlx::query_scalar(
            "SELECT COALESCE((SELECT balance FROM rep_balances WHERE chat_id = $1 AND user_id = $2), 0)",
        )
        .bind(chat_id)
        .bind(uid)
        .fetch_one(pool)
        .await
        .map_err(|err| {
            warn!(chat_id, error = %err, "personal card reputation query failed");
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "Не удалось загрузить репутацию.",
            )
        })?
    } else {
        0
    };

    let (unlocked_count, unlocked_titles) = if show_achievements {
        let badges = crate::db::achievements::load_user_unlocked_badges(pool, chat_id, uid)
            .await
            .map_err(|err| {
                warn!(chat_id, error = %err, "personal card achievements query failed");
                api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "db_error",
                    "Не удалось загрузить достижения.",
                )
            })?;
        let mut seen = std::collections::HashSet::new();
        let mut count = 0usize;
        let mut titles = Vec::new();
        for b in badges {
            if b.level <= 0 || !seen.insert(b.achievement_id.clone()) {
                continue;
            }
            if let Some(def) = find_achievement(&b.achievement_id) {
                count += 1;
                if titles.len() < 5 {
                    titles.push(format!("{} {}", def.emoji, def.title));
                }
            }
        }
        (count, titles)
    } else {
        (0, Vec::new())
    };

    let mut metrics: Vec<(String, String)> = Vec::new();
    if let Some(s) = &stat {
        if show_messages {
            metrics.push((
                "Сообщений".to_owned(),
                format!("{} ({share_pct:.1}%)", format_number(s.user_messages)),
            ));
        }
        if show_lexicon {
            metrics.push((
                "Словарный запас".to_owned(),
                format!(
                    "{} {}",
                    format_number(s.lexicon_size),
                    plural_ru(s.lexicon_size, "слово", "слова", "слов")
                ),
            ));
        }
    }
    if show_reputation {
        metrics.push(("Репутация".to_owned(), format_number(rep_balance)));
    }
    if show_achievements {
        metrics.push((
            "Достижения".to_owned(),
            format!("{unlocked_count}/{}", ACHIEVEMENTS.len()),
        ));
    }

    let top_words: Vec<String> = if show_top_words {
        stat.as_ref()
            .map(|s| {
                s.top_words
                    .iter()
                    .take(5)
                    .map(|w| truncate_chars(&capitalize_first(&w.word), 32))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let (pills_caption, pills): (Option<String>, Vec<String>) = if !top_words.is_empty() {
        (Some("Частые слова:".to_owned()), top_words)
    } else if show_achievements && !unlocked_titles.is_empty() {
        (Some("Достижения:".to_owned()), unlocked_titles)
    } else {
        (None, Vec::new())
    };

    let subtitle = if show_chat_title {
        format!("В чате «{chat_title}»")
    } else {
        "Личная карточка участника".to_owned()
    };

    let card = StatCardInput {
        user_id: uid,
        display_name,
        subtitle,
        avatar_rgba,
        metrics,
        pills_caption,
        top_words: pills.clone(),
    };

    let mut lines: Vec<String> = Vec::new();
    lines.push(if show_chat_title {
        format!(
            "📊 <b>Личная карточка</b> в чате «{}»",
            escape_html(&chat_title)
        )
    } else {
        "📊 <b>Личная карточка участника</b>".to_owned()
    });
    if let Some(s) = &stat {
        if show_messages {
            lines.push(format!(
                "• Сообщений: <b>{}</b> ({share_pct:.1}% чата)",
                format_number(s.user_messages)
            ));
        }
        if show_lexicon {
            lines.push(format!(
                "• Словарный запас: <b>{}</b> {}",
                format_number(s.lexicon_size),
                plural_ru(s.lexicon_size, "слово", "слова", "слов")
            ));
        }
    }
    if show_reputation {
        lines.push(format!(
            "• Репутация: <b>{}</b>",
            format_number(rep_balance)
        ));
    }
    if show_achievements {
        lines.push(format!(
            "• Достижения: <b>{unlocked_count}/{}</b>",
            ACHIEVEMENTS.len()
        ));
    }
    if !pills.is_empty() {
        let label = card
            .pills_caption
            .as_deref()
            .unwrap_or("Частые слова:")
            .trim_end_matches(':');
        let joined = pills
            .iter()
            .map(|w| escape_html(w).into_owned())
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("• {label}: {joined}"));
    }

    // Enforce Telegram's 1024-char photo caption limit by dropping whole trailing lines.
    const CAPTION_VISIBLE_BUDGET: usize = 1000;
    let mut visible: usize = lines
        .iter()
        .map(|l| strip_simple_b_tags(l).chars().count())
        .sum::<usize>()
        + lines.len().saturating_sub(1);
    while visible > CAPTION_VISIBLE_BUDGET && lines.len() > 1 {
        if let Some(last) = lines.pop() {
            visible = visible.saturating_sub(strip_simple_b_tags(&last).chars().count() + 1);
        }
    }

    Ok((card, lines.join("\n")))
}

async fn me_card_handler(
    user: VerifiedWebAppUser,
    Query(q): Query<MeCardQuery>,
    State(rt): State<Arc<WebAppRuntime>>,
) -> Result<Response, ApiError> {
    verify_chat_member(&rt, q.chat_id, user.user.id).await?;
    require_module(&rt, q.chat_id, FeatureModule::Stats).await?;
    let pool = rt.state.db.pool();

    let avatar = fetch_user_avatar(&rt.bot, &rt.state, user.user.id).await;
    let (card_input, _caption_html) = build_personal_card_data(
        pool,
        q.chat_id,
        user.user.id,
        user.user.display_name(),
        avatar,
        true,
        (
            q.show_chat_title,
            q.show_messages,
            q.show_lexicon,
            q.show_top_words,
            q.show_reputation,
            q.show_achievements,
        ),
    )
    .await?;

    let png = {
        let Ok(_permit) = rt.state.renderer.try_admit() else {
            return Err(api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "renderer_busy",
                "Рендерер занят, попробуйте через пару секунд.",
            ));
        };
        rt.state
            .renderer
            .render_stat_card(card_input)
            .await
            .map_err(|err| {
                warn!(chat_id = q.chat_id, error = %err, "personal stat card PNG render failed");
                api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "render_error",
                    "Не удалось собрать PNG-карточку.",
                )
            })?
    };

    let mut resp = (StatusCode::OK, png).into_response();
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("image/png"));
    resp.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=120"),
    );
    Ok(resp)
}

async fn me_share_handler(
    user: VerifiedWebAppUser,
    State(rt): State<Arc<WebAppRuntime>>,
    Json(req): Json<ShareMeRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    verify_chat_member(&rt, req.chat_id, user.user.id).await?;
    require_module(&rt, req.chat_id, FeatureModule::Stats).await?;
    if !rt.check_share_rate_limit(user.user.id) {
        return Err(api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Слишком частые попытки поделиться. Попробуйте через минуту.",
        ));
    }
    let pool = rt.state.db.pool();
    let uid = u64::try_from(user.user.id).map_err(|_| {
        api_error(
            StatusCode::BAD_REQUEST,
            "bad_user",
            "Некорректный ID пользователя.",
        )
    })?;

    let avatar = fetch_user_avatar(&rt.bot, &rt.state, user.user.id).await;
    let (card_input, caption_html) = build_personal_card_data(
        pool,
        req.chat_id,
        user.user.id,
        user.user.display_name(),
        avatar,
        false,
        (
            req.show_chat_title,
            req.show_messages,
            req.show_lexicon,
            req.show_top_words,
            req.show_reputation,
            req.show_achievements,
        ),
    )
    .await?;

    // Direct link embeds chat_id inside startapp; include it ONLY when show_chat_title is explicitly true.
    let show_chat_title = req.show_chat_title.unwrap_or(false);
    let direct_markup = if show_chat_title {
        let link = build_direct_link(
            &rt.state.bot_username,
            rt.state.cfg.webapp.short_name.trim(),
            &rt.signing_secret,
            req.chat_id,
            LaunchTab::Stats,
        );
        url::Url::parse(&link).ok().map(|parsed_url| {
            InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::url(
                "📊 Открыть статистику чата",
                parsed_url,
            )]])
        })
    } else {
        None
    };

    let mut rid_raw = [0u8; 16];
    rand::rng().fill(&mut rid_raw);
    let result_id = format!("statcard_{}", hex::encode(rid_raw));
    let result = if let Some(base_url) = resolved_share_photo_base(&rt.state.cfg) {
        let (jpeg, width, height) = {
            let Ok(_permit) = rt.state.renderer.try_admit() else {
                return Err(api_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "renderer_busy",
                    "Рендерер занят, попробуйте через пару секунд.",
                ));
            };
            rt.state
                .renderer
                .render_stat_card_jpeg(card_input)
                .await
                .map_err(|err| {
                    warn!(chat_id = req.chat_id, error = %err, "personal stat card JPEG render failed");
                    api_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "render_error",
                        "Не удалось собрать JPEG-карточку.",
                    )
                })?
        };

        let mut raw = [0u8; 16];
        rand::rng().fill(&mut raw);
        let key = format!("{}.jpg", hex::encode(raw));
        rt.shared_cards
            .insert(key.clone(), axum::body::Bytes::from(jpeg));

        let photo_url = format!("{base_url}/api/v1/share-cards/{key}");
        let mut photo = InlineQueryResultPhoto::new(
            result_id,
            url::Url::parse(&photo_url).map_err(|_| {
                api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "bad_photo_url",
                    "Некорректный адрес карточки.",
                )
            })?,
            url::Url::parse(&photo_url).map_err(|_| {
                api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "bad_photo_url",
                    "Некорректный адрес превью.",
                )
            })?,
        )
        .photo_width(width)
        .photo_height(height)
        .title("Личная карточка")
        .caption(caption_html)
        .parse_mode(ParseMode::Html);
        if let Some(kb) = direct_markup {
            photo = photo.reply_markup(kb);
        }
        InlineQueryResult::Photo(photo)
    } else {
        let mut article = InlineQueryResultArticle::new(
            result_id,
            "Личная карточка",
            InputMessageContent::Text(
                InputMessageContentText::new(caption_html).parse_mode(ParseMode::Html),
            ),
        );
        if let Some(kb) = direct_markup {
            article = article.reply_markup(kb);
        }
        InlineQueryResult::Article(article)
    };

    let prepared = rt
        .bot
        .save_prepared_inline_message(UserId(uid), result)
        .allow_group_chats(true)
        .allow_user_chats(true)
        .allow_channel_chats(true)
        .await
        .map_err(|err| {
            rt.state.metrics.record_telegram_error(&err);
            warn!(error = %err, "savePreparedInlineMessage failed for stats share");
            api_error(
                StatusCode::BAD_GATEWAY,
                "telegram_error",
                "Telegram не смог подготовить карточку для отправки.",
            )
        })?;

    Ok(Json(json!({
        "prepared_message_id": prepared.id,
    })))
}

#[derive(Debug, Deserialize)]
struct CategoriesQuery {
    chat_id: i64,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    period: Option<String>,
}

#[derive(Debug, sqlx::FromRow)]
struct CategoryLeaderRow {
    first_name: String,
    last_name: Option<String>,
    total: i64,
}

async fn categories_handler(
    user: VerifiedWebAppUser,
    Query(query): Query<CategoriesQuery>,
    State(rt): State<Arc<WebAppRuntime>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    verify_chat_member(&rt, query.chat_id, user.user.id).await?;
    require_module(&rt, query.chat_id, FeatureModule::Stats).await?;
    let cat = match query.category.as_deref().unwrap_or("slang") {
        "mat" => "mat",
        "toxic" => "toxic",
        _ => "slang",
    };
    let days: Option<i64> = match query.period.as_deref().unwrap_or("7d") {
        "7d" => Some(6),
        "30d" => Some(29),
        _ => None,
    };
    let pool = rt.state.db.pool();
    if cat == "mat" {
        let period = match query.period.as_deref().unwrap_or("7d") {
            "7d" => crate::db::stats::StatsPeriod::Days7,
            "30d" => crate::db::stats::StatsPeriod::Days30,
            _ => crate::db::stats::StatsPeriod::All,
        };
        let board = crate::db::profanity::get_chat_profanity_leaderboard(
            pool,
            query.chat_id,
            period,
            crate::db::profanity::ProfanitySort::Pct,
            10,
        )
        .await
        .map_err(|err| {
            warn!(chat_id = query.chat_id, error = %err, "webapp mat stats failed");
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                "Не удалось загрузить рейтинг матершинников.",
            )
        })?;
        let leaders: Vec<serde_json::Value> = board
            .rows
            .iter()
            .enumerate()
            .map(|(i, r)| {
                json!({
                    "rank": i + 1,
                    "name": r.display_name,
                    "count": r.swear_count,
                    "words": r.tracked_words,
                    "pct": (r.swear_pct * 10.0).round() / 10.0,
                    "tier": crate::db::profanity::profanity_tier_ru(r.swear_pct),
                })
            })
            .collect();
        return Ok(Json(json!({
            "category": cat,
            "chat_pct": (board.chat_pct * 10.0).round() / 10.0,
            "total_swears": board.total_swears,
            "total_words": board.total_words,
            "leaders": leaders,
        })));
    }

    let rows: Vec<CategoryLeaderRow> = if let Some(d) = days {
        let since = chrono::Utc::now().date_naive() - chrono::Duration::days(d);
        sqlx::query_as(
            r#"
            SELECT u.first_name, u.last_name, SUM(s.cnt)::BIGINT AS total
            FROM word_category_stats s
            JOIN users u ON u.user_id = s.user_id
            WHERE s.chat_id = $1 AND s.category = $2 AND s.day >= $3
            GROUP BY s.user_id, u.first_name, u.last_name
            HAVING SUM(s.cnt) > 0
            ORDER BY total DESC, s.user_id ASC
            LIMIT 10
            "#,
        )
        .bind(query.chat_id)
        .bind(cat)
        .bind(since)
        .fetch_all(pool)
        .await
    } else {
        sqlx::query_as(
            r#"
            SELECT u.first_name, u.last_name, SUM(s.cnt)::BIGINT AS total
            FROM word_category_stats s
            JOIN users u ON u.user_id = s.user_id
            WHERE s.chat_id = $1 AND s.category = $2
            GROUP BY s.user_id, u.first_name, u.last_name
            HAVING SUM(s.cnt) > 0
            ORDER BY total DESC, s.user_id ASC
            LIMIT 10
            "#,
        )
        .bind(query.chat_id)
        .bind(cat)
        .fetch_all(pool)
        .await
    }
    .map_err(|err| {
        warn!(chat_id = query.chat_id, error = %err, "webapp category stats failed");
        api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            "Не удалось загрузить рейтинг категорий.",
        )
    })?;

    let leaders: Vec<serde_json::Value> = rows
        .into_iter()
        .enumerate()
        .map(|(i, r)| {
            let name = match r
                .last_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(l) => format!("{} {l}", r.first_name.trim()),
                None => r.first_name.trim().to_owned(),
            };
            json!({ "rank": i + 1, "name": name, "count": r.total })
        })
        .collect();

    Ok(Json(json!({
        "category": cat,
        "leaders": leaders,
    })))
}

#[derive(Debug, Deserialize)]
struct QuoteSearchQuery {
    chat_id: i64,
    #[serde(default)]
    q: Option<String>,
}

#[derive(Debug, sqlx::FromRow)]
struct GoldPoolQuoteRow {
    sticker_file_id: String,
    emoji: String,
    author_name: String,
    text: String,
}

async fn quotes_search_handler(
    user: VerifiedWebAppUser,
    Query(query): Query<QuoteSearchQuery>,
    State(rt): State<Arc<WebAppRuntime>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    verify_chat_member(&rt, query.chat_id, user.user.id).await?;
    require_module(&rt, query.chat_id, FeatureModule::Quotes).await?;
    let term = query.q.as_deref().unwrap_or("").trim();
    if term.chars().count() > 80 {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "query_too_long",
            "Поисковый запрос не должен превышать 80 символов.",
        ));
    }
    let pattern = format!(
        "%{}%",
        term.replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    );
    let rows: Vec<GoldPoolQuoteRow> = sqlx::query_as(
        r#"
        SELECT
            spi.sticker_file_id,
            spi.emoji,
            COALESCE(NULLIF(TRIM(CONCAT_WS(' ', u.first_name, u.last_name)), ''), 'Участник') AS author_name,
            COALESCE(m.text, '') AS text
        FROM sticker_pack_items spi
        JOIN sticker_packs sp ON sp.id = spi.pack_id
        LEFT JOIN messages m ON m.chat_id = sp.chat_id AND m.message_id = spi.source_message_id
        LEFT JOIN users u ON u.user_id = m.user_id
        WHERE sp.chat_id = $1
          AND ($2 = '' OR COALESCE(m.text, '') ILIKE $3 ESCAPE '\' OR COALESCE(u.first_name, '') ILIKE $3 ESCAPE '\')
        ORDER BY spi.created_at DESC
        LIMIT 20
        "#,
    )
    .bind(query.chat_id)
    .bind(term)
    .bind(&pattern)
    .fetch_all(rt.state.db.pool())
    .await
    .map_err(|err| {
        warn!(chat_id = query.chat_id, error = %err, "webapp gold pool search failed");
        api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            "Не удалось выполнить поиск по Золотому фонду.",
        )
    })?;

    let items: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|r| {
            let preview: String = r.text.chars().take(140).collect();
            json!({
                "sticker_file_id": r.sticker_file_id,
                "emoji": r.emoji,
                "author": r.author_name,
                "text": preview,
            })
        })
        .collect();

    Ok(Json(json!({ "items": items })))
}

#[derive(Debug, Deserialize)]
struct QuoteShareRequest {
    chat_id: i64,
    sticker_file_id: String,
}

async fn quotes_share_handler(
    user: VerifiedWebAppUser,
    State(rt): State<Arc<WebAppRuntime>>,
    Json(req): Json<QuoteShareRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    verify_chat_member(&rt, req.chat_id, user.user.id).await?;
    require_module(&rt, req.chat_id, FeatureModule::Quotes).await?;
    let belongs: Option<(i64,)> = sqlx::query_as(
        r#"
        SELECT spi.id
        FROM sticker_pack_items spi
        JOIN sticker_packs sp ON sp.id = spi.pack_id
        WHERE sp.chat_id = $1 AND spi.sticker_file_id = $2
        LIMIT 1
        "#,
    )
    .bind(req.chat_id)
    .bind(&req.sticker_file_id)
    .fetch_optional(rt.state.db.pool())
    .await
    .map_err(|_| {
        api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            "Не удалось проверить стикер.",
        )
    })?;
    if belongs.is_none() {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            "sticker_not_found",
            "Этот стикер не принадлежит стикерпакам текущего чата.",
        ));
    }

    let uid = u64::try_from(user.user.id).map_err(|_| {
        api_error(
            StatusCode::BAD_REQUEST,
            "bad_user",
            "Некорректный ID пользователя.",
        )
    })?;
    let sticker = InlineQueryResultCachedSticker::new(
        format!("gold_{}_{}", req.chat_id, belongs.map(|b| b.0).unwrap_or(0)),
        teloxide::types::FileId(req.sticker_file_id),
    );
    let prepared = rt
        .bot
        .save_prepared_inline_message(UserId(uid), InlineQueryResult::CachedSticker(sticker))
        .allow_group_chats(true)
        .allow_user_chats(true)
        .await
        .map_err(|err| {
            rt.state.metrics.record_telegram_error(&err);
            warn!(error = %err, "savePreparedInlineMessage failed for gold pool share");
            api_error(
                StatusCode::BAD_GATEWAY,
                "telegram_error",
                "Telegram не смог подготовить стикер для отправки.",
            )
        })?;

    Ok(Json(json!({
        "prepared_message_id": prepared.id,
    })))
}
