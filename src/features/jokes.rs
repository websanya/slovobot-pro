use std::sync::Arc;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use moka::ops::compute::Op;
use moka::sync::Cache as SyncCache;
use scraper::{Html, Node, Selector};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tokio_util::task::TaskTracker;
use tracing::{Instrument, Span, field, info_span, warn};

use crate::config::LlmConfig;
use crate::db::anek::{self, CachedJoke};
use crate::error::AppResult;
use crate::features::text::escape_html;
use crate::observability::{AnekdotOutcome, Metrics, record_span_error};
use crate::render::assets::read_response_bytes_limited;

const ANEKDOT_RANDOM_URL: &str = "https://www.anekdot.ru/random/anekdot/";
const MAX_ANEKDOT_HTML_BYTES: usize = 2 * 1024 * 1024;
const MAX_LLM_RESPONSE_BYTES: usize = 512 * 1024;
const MAX_LLM_TOPIC_CHARS: usize = 200;

static BOX_SEL: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("div.topicbox[data-id]").expect("valid css selector"));
static TEXT_SEL: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("div.text").expect("valid css selector"));
static ANEK_PREFETCH_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

struct PrefetchResetGuard;

impl Drop for PrefetchResetGuard {
    fn drop(&mut self) {
        ANEK_PREFETCH_IN_FLIGHT.store(false, Ordering::Release);
    }
}

pub fn parse_anekdot_html(html: &str) -> Vec<(String, Option<String>)> {
    let document = Html::parse_document(html);

    let mut out = Vec::new();
    let mut body = String::with_capacity(256);
    for topic in document.select(&BOX_SEL) {
        let data_id = topic.value().attr("data-id").unwrap_or("").trim();
        let Some(text_el) = topic.select(&TEXT_SEL).next() else {
            continue;
        };

        // Traverse DOM nodes directly to preserve <br> newlines without inner_html + re-parse
        body.clear();
        for node in text_el.descendants() {
            match node.value() {
                Node::Text(t) => body.push_str(t),
                Node::Element(el) if el.name().eq_ignore_ascii_case("br") => body.push('\n'),
                _ => {}
            }
        }
        let clean = body.trim();
        if clean.len() < 12 || clean.len() > 3500 {
            continue;
        }
        let url = if !data_id.is_empty() && data_id.bytes().all(|b| b.is_ascii_digit()) {
            Some(format!("https://www.anekdot.ru/id/{data_id}/"))
        } else {
            None
        };
        out.push((clean.to_owned(), url));
    }
    out
}

pub async fn get_random_anekdot(
    pool: &PgPool,
    http: &reqwest::Client,
    metrics: &Arc<Metrics>,
    tasks: &TaskTracker,
) -> AppResult<Option<CachedJoke>> {
    let unserved = anek::count_unserved_jokes(pool).await.unwrap_or(0);
    if unserved == 0 {
        // Cold or exhausted unserved cache: fetch once synchronously, falling back to cached jokes on failure
        match fetch_and_cache_anekdots(pool, http, metrics).await {
            Ok(n) => {
                if n == 0 {
                    warn!("anekdot.ru scrape returned 0 new jokes");
                }
            }
            Err(err) => {
                warn!(error = %err, "failed to fetch fresh jokes from anekdot.ru; falling back to cache");
            }
        }
    } else if unserved < 5
        && ANEK_PREFETCH_IN_FLIGHT
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    {
        // Non-blocking background refill while serving immediately from the remaining unserved buffer
        let pool_bg = pool.clone();
        let http_bg = http.clone();
        let metrics = Arc::clone(metrics);
        tasks.spawn(
            async move {
                let _guard = PrefetchResetGuard;
                match fetch_and_cache_anekdots(&pool_bg, &http_bg, &metrics).await {
                    Ok(0) => warn!("background anekdot.ru prefetch returned 0 new jokes"),
                    Ok(_) => {}
                    Err(err) => warn!(error = %err, "background anekdot.ru prefetch failed"),
                }
            }
            .in_current_span(),
        );
    }
    anek::pop_lru_joke(pool).await
}

async fn fetch_and_cache_anekdots(
    pool: &PgPool,
    http: &reqwest::Client,
    metrics: &Metrics,
) -> AppResult<usize> {
    async {
        let result = fetch_anekdot_page(pool, http).await;
        metrics.record_anekdot_fetch(match &result {
            Ok(0) => AnekdotOutcome::Empty,
            Ok(_) => AnekdotOutcome::Ok,
            Err(err) => {
                record_span_error(err);
                AnekdotOutcome::Error
            }
        });
        result
    }
    .instrument(info_span!(
        "http.anekdot_ru",
        otel.kind = "client",
        error.kind = field::Empty
    ))
    .await
}

async fn fetch_anekdot_page(pool: &PgPool, http: &reqwest::Client) -> AppResult<usize> {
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
    let bytes = read_response_bytes_limited(resp, MAX_ANEKDOT_HTML_BYTES)
        .await
        .ok_or_else(|| {
            crate::error::AppError::Other(anyhow::anyhow!("anekdot.ru response too large"))
        })?;
    let parsed = tokio::task::spawn_blocking(move || {
        let html = String::from_utf8_lossy(&bytes);
        parse_anekdot_html(&html)
    })
    .await
    .map_err(|err| {
        crate::error::AppError::Other(anyhow::anyhow!("anek parse task failed: {err}"))
    })?;
    anek::store_jokes(pool, &parsed).await
}

pub fn format_anekdot_html(joke: &CachedJoke) -> String {
    let escaped = escape_html(&joke.body);
    match joke
        .source_url
        .as_deref()
        .filter(|u| u.starts_with("https://"))
    {
        Some(url) => format!("{escaped} <a href=\"{}\">.</a>", escape_html(url)),
        None => escaped.into_owned(),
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

fn is_loopback_base_url(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw) else {
        return false;
    };
    matches!(
        parsed.host_str(),
        Some("127.0.0.1" | "localhost" | "::1" | "[::1]")
    )
}

pub async fn generate_ai_joke(
    http: &reqwest::Client,
    cfg: &LlmConfig,
    cooldowns: &SyncCache<i64, Instant>,
    user_id: i64,
    topic: Option<&str>,
) -> AiJokeOutcome {
    if cfg.api_key.trim().is_empty() && !is_loopback_base_url(&cfg.base_url) {
        return AiJokeOutcome::NotConfigured;
    }

    let now = Instant::now();
    let mut remaining_secs: Option<u64> = None;
    cooldowns.entry(user_id).and_compute_with(|maybe_entry| {
        if let Some(entry) = maybe_entry {
            let elapsed = now.duration_since(*entry.value()).as_secs();
            if elapsed < cfg.user_cooldown_secs {
                remaining_secs = Some(cfg.user_cooldown_secs - elapsed);
                return Op::Nop;
            }
        }
        Op::Put(now)
    });
    if let Some(wait) = remaining_secs {
        return AiJokeOutcome::Cooldown(wait);
    }

    let user_prompt = match topic.map(str::trim).filter(|s| !s.is_empty()) {
        Some(t) => {
            let clean_topic: String = t.chars().take(MAX_LLM_TOPIC_CHARS).collect();
            format!("Придумай короткий остроумный анекдот на тему: {clean_topic}")
        }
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

    async {
        let outcome = request_ai_joke(req).await;
        if matches!(&outcome, AiJokeOutcome::UpstreamError(_)) {
            Span::current().record("error.kind", "http");
        }
        outcome
    }
    .instrument(info_span!(
        "llm.chat_completions",
        otel.kind = "client",
        error.kind = field::Empty
    ))
    .await
}

async fn request_ai_joke(req: reqwest::RequestBuilder) -> AiJokeOutcome {
    match req.send().await {
        Ok(resp) => {
            if !resp.status().is_success() {
                let code = resp.status();
                return AiJokeOutcome::UpstreamError(format!("HTTP {code}"));
            }
            let Some(bytes) = read_response_bytes_limited(resp, MAX_LLM_RESPONSE_BYTES).await
            else {
                return AiJokeOutcome::UpstreamError("ответ модели превышает лимит".to_owned());
            };
            match serde_json::from_slice::<ChatCompletionResponse>(&bytes) {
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
                Err(err) => AiJokeOutcome::UpstreamError(format!("invalid JSON response: {err}")),
            }
        }
        Err(err) => AiJokeOutcome::UpstreamError(err.without_url().to_string()),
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
