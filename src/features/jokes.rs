use std::time::{Duration, Instant};

use dashmap::DashMap;
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tracing::warn;

use crate::config::LlmConfig;
use crate::db::anek::{self, CachedJoke};
use crate::error::AppResult;
use crate::features::text::escape_html;

const ANEKDOT_RANDOM_URL: &str = "https://www.anekdot.ru/random/anekdot/";

pub fn parse_anekdot_html(html: &str) -> Vec<(String, Option<String>)> {
    let document = Html::parse_document(html);
    let box_sel = Selector::parse("div.topicbox[data-id]").expect("valid css selector");
    let text_sel = Selector::parse("div.text").expect("valid css selector");

    let mut out = Vec::new();
    for topic in document.select(&box_sel) {
        let data_id = topic.value().attr("data-id").unwrap_or("").trim();
        let Some(text_el) = topic.select(&text_sel).next() else {
            continue;
        };

        // Preserve <br> line breaks cleanly
        let raw_html = text_el.inner_html();
        let normalized = raw_html
            .replace("<br>", "\n")
            .replace("<br/>", "\n")
            .replace("<br />", "\n");
        let frag = Html::parse_fragment(&normalized);
        let body: String = frag.root_element().text().collect();
        let clean = body.trim().to_owned();
        if clean.len() < 12 || clean.len() > 3500 {
            continue;
        }
        let url = if !data_id.is_empty() && data_id.chars().all(|c| c.is_ascii_digit()) {
            Some(format!("https://www.anekdot.ru/id/{data_id}/"))
        } else {
            None
        };
        out.push((clean, url));
    }
    out
}

pub async fn get_random_anekdot(
    pool: &PgPool,
    http: &reqwest::Client,
) -> AppResult<Option<CachedJoke>> {
    let unserved = anek::count_unserved_jokes(pool).await.unwrap_or(0);
    if unserved < 5 {
        match fetch_and_cache_anekdots(pool, http).await {
            Ok(n) => {
                if n == 0 {
                    warn!("anekdot.ru scrape returned 0 new jokes");
                }
            }
            Err(err) => {
                warn!(error = %err, "failed to fetch fresh jokes from anekdot.ru; falling back to cache");
            }
        }
    }
    anek::pop_lru_joke(pool).await
}

async fn fetch_and_cache_anekdots(pool: &PgPool, http: &reqwest::Client) -> AppResult<usize> {
    let resp = http
        .get(ANEKDOT_RANDOM_URL)
        .header(
            reqwest::header::USER_AGENT,
            "slovobot-pro/0.1 (+https://github.com/websanya/slovobot-pro)",
        )
        .timeout(Duration::from_secs(12))
        .send()
        .await?
        .error_for_status()?;
    let html = resp.text().await?;
    let parsed = parse_anekdot_html(&html);
    anek::store_jokes(pool, &parsed).await
}

pub fn format_anekdot_html(joke: &CachedJoke) -> String {
    let escaped = escape_html(&joke.body);
    match &joke.source_url {
        Some(url) => format!("{escaped} <a href=\"{}\">.</a>", escape_html(url)),
        None => escaped,
    }
}

#[derive(Serialize)]
struct ChatCompletionRequest {
    model: String,
    messages: Vec<ChatMessage>,
    temperature: f32,
    max_tokens: u32,
}

#[derive(Serialize)]
struct ChatMessage {
    role: &'static str,
    content: String,
}

#[derive(Deserialize)]
struct ChatCompletionResponse {
    choices: Vec<ChatChoice>,
}

#[derive(Deserialize)]
struct ChatChoice {
    message: ChatChoiceMessage,
}

#[derive(Deserialize)]
struct ChatChoiceMessage {
    content: Option<String>,
}

pub enum AiJokeOutcome {
    Joke(String),
    NotConfigured,
    Cooldown(u64),
    UpstreamError(String),
}

pub async fn generate_ai_joke(
    http: &reqwest::Client,
    cfg: &LlmConfig,
    cooldowns: &DashMap<i64, Instant>,
    user_id: i64,
    topic: Option<&str>,
) -> AiJokeOutcome {
    if cfg.api_key.trim().is_empty()
        && !cfg.base_url.contains("127.0.0.1")
        && !cfg.base_url.contains("localhost")
    {
        return AiJokeOutcome::NotConfigured;
    }

    let now = Instant::now();
    if let Some(prev) = cooldowns.get(&user_id) {
        let elapsed = now.duration_since(*prev).as_secs();
        if elapsed < cfg.user_cooldown_secs {
            return AiJokeOutcome::Cooldown(cfg.user_cooldown_secs - elapsed);
        }
    }
    cooldowns.insert(user_id, now);

    let user_prompt = match topic.map(str::trim).filter(|s| !s.is_empty()) {
        Some(t) => format!("Придумай короткий остроумный анекдот на тему: {t}"),
        None => "Придумай короткий остроумный анекдот на случайную жизненную или айтишную тему."
            .to_owned(),
    };

    let endpoint = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));
    let body = ChatCompletionRequest {
        model: cfg.model.clone(),
        messages: vec![
            ChatMessage {
                role: "system",
                content: "Ты остроумный автор коротких анекдотов на русском языке. Отвечай ТОЛЬКО текстом самого анекдота (2-6 строк), без вступлений, пояснений и кавычек. Пиши е вместо ё.".to_owned(),
            },
            ChatMessage {
                role: "user",
                content: user_prompt,
            },
        ],
        temperature: 0.95,
        max_tokens: 280,
    };

    let mut req = http
        .post(&endpoint)
        .timeout(Duration::from_secs(cfg.timeout_secs))
        .json(&body);
    if !cfg.api_key.trim().is_empty() {
        req = req.bearer_auth(cfg.api_key.trim());
    }

    match req.send().await {
        Ok(resp) => {
            if !resp.status().is_success() {
                let code = resp.status();
                return AiJokeOutcome::UpstreamError(format!("HTTP {code}"));
            }
            match resp.json::<ChatCompletionResponse>().await {
                Ok(parsed) => {
                    let text = parsed
                        .choices
                        .into_iter()
                        .next()
                        .and_then(|c| c.message.content)
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty());
                    match text {
                        Some(j) => AiJokeOutcome::Joke(j),
                        None => AiJokeOutcome::UpstreamError("пустой ответ модели".to_owned()),
                    }
                }
                Err(err) => AiJokeOutcome::UpstreamError(err.to_string()),
            }
        }
        Err(err) => AiJokeOutcome::UpstreamError(err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrapes_anekdot_ru_html_boxes() {
        let html = r#"
        <html><body>
            <div class="topicbox" data-id="123456">
                <div class="text">— Почему программисты на Rust спокойные?<br>— Потому что компилятор уже всё проверил.</div>
            </div>
            <div class="topicbox" data-id="bad"><div class="text">tiny</div></div>
        </body></html>"#;
        let parsed = parse_anekdot_html(html);
        assert_eq!(parsed.len(), 1);
        assert!(parsed[0].0.contains("компилятор"));
        assert!(parsed[0].0.contains('\n'));
        assert_eq!(
            parsed[0].1.as_deref(),
            Some("https://www.anekdot.ru/id/123456/")
        );
    }
}
