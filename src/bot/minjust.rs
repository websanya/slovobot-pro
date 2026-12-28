//! Federal list of extremist materials: local copy, random entry and posts about new ones.

use std::sync::LazyLock;
use std::time::Duration;

use scraper::{Html, Selector};
use sqlx::PgPool;
use teloxide::RequestError;
use teloxide::types::ChatId;
use tracing::warn;

use crate::bot::handlers::handle_chat_migration;
use crate::bot::telegram::send_html_with_collapse_title;
use crate::bot::{AppBot, AppState};
use crate::error::{AppError, AppResult};
use crate::features::jokes::USER_AGENT;
use crate::features::text::escape_html;
use crate::http::read_response_bytes_limited;

const FEED_URL: &str = "https://minjust.gov.ru/ru/subscription/rss/extremist_materials/";
// The feed always carries the whole list (about 3 MB in 2026).
const MAX_FEED_BYTES: usize = 16 * 1024 * 1024;

static ITEM_SEL: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("item").expect("valid css selector"));
static TITLE_SEL: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("title").expect("valid css selector"));
static DESCRIPTION_SEL: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("description").expect("valid css selector"));

fn parse_feed(xml: &str) -> (Vec<i32>, Vec<String>) {
    Html::parse_document(xml)
        .select(&ITEM_SEL)
        .filter_map(|item| {
            let text = |sel| Some(item.select(sel).next()?.text().collect::<String>());
            let id = text(&TITLE_SEL)?.trim().parse::<i32>().ok()?;
            // The description is HTML escaped inside XML, so it needs a second pass.
            let html = text(&DESCRIPTION_SEL)?.replace("<br/>", "\n");
            let plain: String = Html::parse_fragment(&html).root_element().text().collect();
            let body = plain.trim();
            let body = body.strip_prefix("Материал:").unwrap_or(body);
            let body = body
                .rsplit_once("Дата включения:")
                .map_or(body, |(body, _)| body)
                .trim();
            (!body.is_empty()).then(|| (id, body.to_owned()))
        })
        .unzip()
}

pub async fn refresh(pool: &PgPool, http: &reqwest::Client) -> AppResult<()> {
    let resp = http
        .get(FEED_URL)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(reqwest::Error::without_url)?;
    let bytes = read_response_bytes_limited(resp, MAX_FEED_BYTES)
        .await
        .map_err(|err| {
            AppError::Other(anyhow::anyhow!("could not read the minjust feed: {err}"))
        })?;
    let (ids, bodies) =
        tokio::task::spawn_blocking(move || parse_feed(&String::from_utf8_lossy(&bytes)))
            .await
            .map_err(|err| AppError::Other(anyhow::anyhow!("minjust parse task failed: {err}")))?;
    if ids.is_empty() {
        return Err(AppError::Other(anyhow::anyhow!(
            "the minjust feed has no materials"
        )));
    }
    sqlx::query(
        "INSERT INTO extremist_materials (id, body)
         SELECT DISTINCT ON (id) id, body FROM UNNEST($1::int[], $2::text[]) AS t(id, body)
         ON CONFLICT (id) DO UPDATE SET body = EXCLUDED.body
         WHERE extremist_materials.body <> EXCLUDED.body",
    )
    .bind(&ids)
    .bind(&bodies)
    .execute(pool)
    .await?;
    Ok(())
}

/// `<code>` stops Telegram from turning addresses in the text into links. It is closed on every
/// line, and lines stay below the message limit, because long messages are split between lines.
fn format_material((id, body): &(i32, String)) -> String {
    const MAX_LINE_UTF16: usize = 3500;
    let mut html = format!("<b>№ {id}</b>\n<code>");
    let mut line_utf16 = 0;
    for ch in body.chars() {
        if ch == '\n' || line_utf16 >= MAX_LINE_UTF16 {
            html.push_str("</code>\n<code>");
            line_utf16 = 0;
        }
        if ch != '\n' {
            let mut buf = [0; 4];
            let escaped = escape_html(ch.encode_utf8(&mut buf));
            line_utf16 += escaped.encode_utf16().count();
            html.push_str(&escaped);
        }
    }
    html.push_str("</code>");
    html
}

pub async fn random_material(pool: &PgPool) -> AppResult<Option<String>> {
    let material = sqlx::query_as::<_, (i32, String)>(
        "SELECT id, body FROM extremist_materials ORDER BY random() LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;
    Ok(material.as_ref().map(format_material))
}

/// Subscribes the chat starting after the newest known material.
/// Returns `false` when the list has not been loaded yet, so there is no starting point.
pub async fn subscribe(pool: &PgPool, chat_id: ChatId) -> AppResult<bool> {
    let last_id: Option<i32> = sqlx::query_scalar(
        "UPDATE chats SET minjust_last_id =
             COALESCE(minjust_last_id, (SELECT MAX(id) FROM extremist_materials))
         WHERE chat_id = $1 RETURNING minjust_last_id",
    )
    .bind(chat_id.0)
    .fetch_one(pool)
    .await?;
    Ok(last_id.is_some())
}

pub async fn unsubscribe(pool: &PgPool, chat_id: ChatId) -> AppResult<()> {
    sqlx::query("UPDATE chats SET minjust_last_id = NULL WHERE chat_id = $1")
        .bind(chat_id.0)
        .execute(pool)
        .await?;
    Ok(())
}

/// Posts materials added since the last post to every subscribed chat, one post per chat.
pub async fn announce_new(bot: &AppBot, state: &AppState) -> AppResult<()> {
    let pool = state.db.pool();
    let chats: Vec<(i64, i32)> = sqlx::query_as(
        "SELECT chat_id, minjust_last_id FROM chats
         WHERE minjust_last_id < (SELECT MAX(id) FROM extremist_materials)
         AND module_fun AND bot_status NOT IN ('left', 'kicked') ORDER BY chat_id",
    )
    .fetch_all(pool)
    .await?;
    for (chat_id, last_id) in chats {
        if state.shutdown.is_cancelled() {
            break;
        }
        let materials: Vec<(i32, String)> =
            sqlx::query_as("SELECT id, body FROM extremist_materials WHERE id > $1 ORDER BY id")
                .bind(last_id)
                .fetch_all(pool)
                .await?;
        let Some(&(newest, _)) = materials.last() else {
            continue;
        };
        // Claim before sending: no transaction is held during HTTP I/O, and a chat that
        // unsubscribed or migrated meanwhile is skipped.
        let claimed = sqlx::query(
            "UPDATE chats SET minjust_last_id = $3 WHERE chat_id = $1 AND minjust_last_id = $2",
        )
        .bind(chat_id)
        .bind(last_id)
        .bind(newest)
        .execute(pool)
        .await?;
        if claimed.rows_affected() == 0 {
            continue;
        }
        let reply = format!(
            "<b>Новое в списке экстремистских материалов</b>\n\n{}",
            materials
                .iter()
                .map(format_material)
                .collect::<Vec<_>>()
                .join("\n\n")
        );
        // Telegram has no idempotency key. Keep the claim if delivery is ambiguous.
        let result = tokio::time::timeout(
            Duration::from_secs(10),
            send_html_with_collapse_title(
                bot,
                &state.metrics,
                ChatId(chat_id),
                None,
                None,
                &reply,
                None,
                Default::default(),
            ),
        )
        .await;
        let error = match result {
            Ok(Ok(_)) => continue,
            Ok(Err(error)) => error,
            Err(_) => {
                warn!(chat_id, "minjust post timed out");
                continue;
            }
        };
        warn!(
            chat_id,
            error_kind = error.kind_str(),
            "minjust post failed"
        );
        let AppError::Telegram(error) = error else {
            continue;
        };
        state.metrics.record_telegram_error(&error);
        let new_chat_id = match error {
            RequestError::MigrateToChatId(new_id) => new_id.0,
            RequestError::RetryAfter(_) => chat_id,
            _ => continue,
        };
        // Not delivered: give the claim back on both IDs so the next round posts it.
        sqlx::query(
            "UPDATE chats SET minjust_last_id = $2
             WHERE chat_id = ANY($1) AND minjust_last_id = $3",
        )
        .bind([chat_id, new_chat_id])
        .bind(last_id)
        .bind(newest)
        .execute(pool)
        .await?;
        handle_chat_migration(state, chat_id, new_chat_id).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::telegram::format_telegram_html_chunks;

    #[test]
    fn long_materials_keep_code_tags_balanced_in_every_message() {
        let body = format!("example.com\n{}", "\"ы<".repeat(3000));
        let html = format_material(&(7, body));
        assert!(html.starts_with("<b>№ 7</b>\n<code>example.com</code>\n<code>&quot;ы&lt;"));
        let chunks = format_telegram_html_chunks(&html, 4096);
        assert!(chunks.len() > 1);
        for chunk in chunks {
            assert!(chunk.encode_utf16().count() <= 4096);
            assert_eq!(
                chunk.matches("<code>").count(),
                chunk.matches("</code>").count()
            );
        }
    }

    #[test]
    fn parses_feed_items_and_skips_malformed_ones() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0"><channel><title>Список</title><link>https://minjust.gov.ru/</link><description>Все</description>
<item><title>5530</title><link>https://minjust.gov.ru/ru/extremist-materials/?id=10443</link><description>Материал:&lt;br/&gt;Книга &amp;quot;А &amp;amp; Б&amp;quot; (решение от 01.12.2026)&lt;br/&gt;Дата включения:&lt;br/&gt;14.12.2026</description><guid>x</guid></item>
<item><title>нет</title><description>Материал:&lt;br/&gt;Без номера</description></item>
<item><title>1</title><link>https://minjust.gov.ru/ru/extremist-materials/?id=4960</link><description>Материал:&lt;br/&gt;Музыкальный альбом "Музыка белых";</description></item>
</channel></rss>"#;
        assert_eq!(
            parse_feed(xml),
            (
                vec![5530, 1],
                vec![
                    "Книга \"А & Б\" (решение от 01.12.2026)".to_owned(),
                    "Музыкальный альбом \"Музыка белых\";".to_owned(),
                ]
            )
        );
    }
}
