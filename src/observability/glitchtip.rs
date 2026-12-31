//! Minimal GlitchTip / Sentry error reporting over the legacy `store` endpoint.
//!
//! ZERO PII invariant: never pass chat ids, user ids, usernames, message text,
//! prompts or the DSN into this module. Messages and tags should be static,
//! operator-authored strings. The scrubber below is only a safety net and cannot
//! recognize arbitrary free text. Raw panic payloads are never transmitted.
//!
//! Capture calls never block and never await: they only `try_send` into a
//! bounded queue. Deduplication, rate limiting and HTTP live in one worker task.
//! With `panic = "abort"` a queued panic event is lost when the process dies.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::{SecondsFormat, Utc};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;
use url::Url;

const QUEUE_CAPACITY: usize = 32;
const RATE_LIMIT_MAX: usize = 6;
const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);
const DEDUP_WINDOW: Duration = Duration::from_secs(3600);
const DEDUP_MAX_ENTRIES: usize = 1024;
const WARN_INTERVAL: Duration = Duration::from_secs(60);
const MAX_MESSAGE_CHARS: usize = 500;
const MAX_TAG_CHARS: usize = 100;
const SERVER_NAME: &str = "slovobot-pro";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const FORBIDDEN_TAGS: &[&str] = &[
    "chat", "chat_id", "user", "user_id", "username", "text", "message", "prompt", "dsn",
];

static GLOBAL: OnceLock<GlitchTipClient> = OnceLock::new();

/// Installs the process-wide client. Later calls are ignored.
pub fn init_global(client: GlitchTipClient) {
    let _ = GLOBAL.set(client);
}

pub fn global() -> Option<&'static GlitchTipClient> {
    GLOBAL.get()
}

#[derive(Clone)]
pub struct GlitchTipConfig {
    public_key: String,
    store_url: Url,
    project_id: String,
}

impl fmt::Debug for GlitchTipConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GlitchTipConfig")
            .field("dsn", &"[REDACTED]")
            .field("public_key", &"[REDACTED]")
            .field("store_url", &self.store_url.as_str())
            .field("project_id", &self.project_id)
            .finish()
    }
}

impl GlitchTipConfig {
    /// Reads `SENTRY_DSN`, falling back to `GLITCHTIP_DSN`.
    /// Returns `None` if neither is set or the chosen value is invalid.
    pub fn from_env() -> Option<Self> {
        let dsn = select_dsn(
            std::env::var("SENTRY_DSN").ok(),
            std::env::var("GLITCHTIP_DSN").ok(),
        )?;
        let config = Self::from_dsn(&dsn);
        if config.is_none() {
            tracing::warn!("error reporting disabled: DSN is invalid");
        }
        config
    }

    pub fn from_dsn(dsn: &str) -> Option<Self> {
        let mut url = Url::parse(dsn.trim()).ok()?;
        if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none_or(str::is_empty) {
            return None;
        }
        if url.query().is_some() || url.fragment().is_some() {
            return None;
        }

        let public_key = url.username().to_string();
        let key_is_valid = !public_key.is_empty()
            && public_key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !key_is_valid {
            return None;
        }

        let path = url.path().trim_end_matches('/').to_string();
        let (prefix, project_id) = path.rsplit_once('/')?;
        if project_id.is_empty() || !project_id.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if prefix.split('/').skip(1).any(str::is_empty) {
            return None;
        }

        let store_path = format!("{prefix}/api/{project_id}/store/");
        let project_id = project_id.to_string();
        url.set_username("").ok()?;
        url.set_password(None).ok()?;
        url.set_path(&store_path);

        Some(Self {
            public_key,
            store_url: url,
            project_id,
        })
    }
}

fn select_dsn(primary: Option<String>, fallback: Option<String>) -> Option<String> {
    [primary, fallback]
        .into_iter()
        .flatten()
        .find(|value| !value.trim().is_empty())
}

struct SentryEvent {
    event_id: String,
    timestamp: String,
    level: &'static str,
    /// Raw value, used only as the local dedup key. Scrubbed before sending.
    fingerprint: String,
    message: String,
    tags: Vec<(String, String)>,
    dedup: bool,
}

impl SentryEvent {
    fn to_json(&self, environment: &str) -> serde_json::Value {
        let tags: serde_json::Map<String, serde_json::Value> = self
            .tags
            .iter()
            .map(|(key, value)| (key.clone(), serde_json::Value::from(value.as_str())))
            .collect();

        serde_json::json!({
            "event_id": self.event_id,
            "timestamp": self.timestamp,
            "platform": "other",
            "level": self.level,
            "release": format!("{SERVER_NAME}@{VERSION}"),
            "environment": environment,
            "server_name": SERVER_NAME,
            "message": self.message,
            "fingerprint": [scrub(&self.fingerprint, MAX_TAG_CHARS)],
            "tags": tags,
        })
    }
}

#[derive(Clone)]
pub struct GlitchTipClient {
    inner: Arc<Inner>,
}

struct Inner {
    sender: mpsc::Sender<SentryEvent>,
    stop: Arc<Notify>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl GlitchTipClient {
    /// Spawns the background worker. Must be called inside a Tokio runtime.
    /// Returns `None` if there is no runtime or the HTTP client cannot be built.
    pub fn new(config: GlitchTipConfig) -> Option<Self> {
        let runtime = tokio::runtime::Handle::try_current().ok()?;
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(3))
            .no_proxy()
            .build()
            .ok()?;
        let environment = std::env::var("SENTRY_ENVIRONMENT")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| {
                std::env::var("DEPLOYMENT_ENVIRONMENT")
                    .ok()
                    .filter(|value| !value.trim().is_empty())
            })
            .unwrap_or_else(|| "production".to_string());

        let (sender, receiver) = mpsc::channel::<SentryEvent>(QUEUE_CAPACITY);
        let stop = Arc::new(Notify::new());
        let worker = runtime.spawn(run_worker(
            config,
            http,
            environment,
            receiver,
            Arc::clone(&stop),
        ));

        Some(Self {
            inner: Arc::new(Inner {
                sender,
                stop,
                worker: Mutex::new(Some(worker)),
            }),
        })
    }

    /// Queues an event without blocking. It is dropped if the queue is full.
    pub fn capture_error(
        &self,
        fingerprint: &str,
        level: &str,
        message: &str,
        tags: &[(&str, &str)],
        dedup: bool,
    ) {
        let tags = tags
            .iter()
            .filter(|(key, _)| {
                !FORBIDDEN_TAGS
                    .iter()
                    .any(|forbidden| key.eq_ignore_ascii_case(forbidden))
            })
            .map(|(key, value)| (key.to_string(), scrub(value, MAX_TAG_CHARS)))
            .collect();

        self.enqueue(
            fingerprint.to_string(),
            normalize_level(level),
            scrub(message, MAX_MESSAGE_CHARS),
            tags,
            dedup,
        );
    }

    /// Safe to call from a panic hook: no locks, no logging, no awaiting.
    /// Only a static panic category and a trimmed source location are sent,
    /// because panic payloads can embed user text.
    pub fn capture_panic(&self, location: Option<&str>, message: &str) {
        let location = location.map_or_else(|| "unknown".to_string(), sanitize_location);
        let category = classify_panic(message);

        self.enqueue(
            format!("panic:{location}"),
            "fatal",
            format!("panic ({category}) at {location}"),
            vec![("kind".to_string(), "panic".to_string())],
            true,
        );
    }

    /// Stops accepting events and flushes the queue for at most `timeout`.
    /// Affects every clone of this client, including the global one.
    pub async fn shutdown(self, timeout: Duration) {
        self.inner.stop.notify_one();
        let worker = self
            .inner
            .worker
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());

        if let Some(mut worker) = worker
            && tokio::time::timeout(timeout, &mut worker).await.is_err()
        {
            worker.abort();
        }
    }

    fn enqueue(
        &self,
        fingerprint: String,
        level: &'static str,
        message: String,
        tags: Vec<(String, String)>,
        dedup: bool,
    ) {
        let event = SentryEvent {
            event_id: format!("{:032x}", rand::random::<u128>()),
            timestamp: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
            level,
            fingerprint,
            message,
            tags,
            dedup,
        };
        let _ = self.inner.sender.try_send(event);
    }
}

async fn run_worker(
    config: GlitchTipConfig,
    http: reqwest::Client,
    environment: String,
    mut receiver: mpsc::Receiver<SentryEvent>,
    stop: Arc<Notify>,
) {
    let auth = format!(
        "Sentry sentry_version=7, sentry_key={}, sentry_client={SERVER_NAME}/{VERSION}",
        config.public_key
    );
    let mut limiter = RateLimiter::new(RATE_LIMIT_MAX, RATE_LIMIT_WINDOW);
    let mut dedup = Deduplicator::new(DEDUP_WINDOW, DEDUP_MAX_ENTRIES);
    let mut warnings = RateLimiter::new(1, WARN_INTERVAL);
    let mut closing = false;

    loop {
        let next = tokio::select! {
            biased;
            _ = stop.notified(), if !closing => {
                receiver.close();
                closing = true;
                continue;
            }
            event = receiver.recv() => event,
        };
        let Some(event) = next else { break };

        let now = Instant::now();
        if event.dedup && dedup.is_suppressed(&event.fingerprint, now) {
            continue;
        }
        if !limiter.try_acquire(now) {
            continue;
        }

        let body = event.to_json(&environment).to_string();
        let result = http
            .post(config.store_url.clone())
            .header("X-Sentry-Auth", auth.as_str())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await;

        match result {
            Ok(response) if response.status().is_success() => {
                if event.dedup {
                    dedup.record(event.fingerprint, Instant::now());
                }
            }
            Ok(response) => {
                if warnings.try_acquire(Instant::now()) {
                    tracing::warn!(status = %response.status(), "error report rejected");
                }
            }
            Err(err) => {
                if warnings.try_acquire(Instant::now()) {
                    tracing::warn!(error = %err.without_url(), "error report send failed");
                }
            }
        }
    }
}

struct RateLimiter {
    max: usize,
    window: Duration,
    spent: VecDeque<Instant>,
}

impl RateLimiter {
    fn new(max: usize, window: Duration) -> Self {
        Self {
            max,
            window,
            spent: VecDeque::with_capacity(max),
        }
    }

    fn try_acquire(&mut self, now: Instant) -> bool {
        while self
            .spent
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= self.window)
        {
            self.spent.pop_front();
        }
        if self.spent.len() >= self.max {
            return false;
        }
        self.spent.push_back(now);
        true
    }
}

struct Deduplicator {
    window: Duration,
    capacity: usize,
    seen: HashMap<String, Instant>,
}

impl Deduplicator {
    fn new(window: Duration, capacity: usize) -> Self {
        Self {
            window,
            capacity,
            seen: HashMap::new(),
        }
    }

    fn is_suppressed(&self, fingerprint: &str, now: Instant) -> bool {
        self.seen
            .get(fingerprint)
            .is_some_and(|at| now.saturating_duration_since(*at) < self.window)
    }

    fn record(&mut self, fingerprint: String, now: Instant) {
        let window = self.window;
        self.seen
            .retain(|_, at| now.saturating_duration_since(*at) < window);

        if self.seen.len() >= self.capacity && !self.seen.contains_key(&fingerprint) {
            let oldest = self
                .seen
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                self.seen.remove(&oldest);
            }
        }
        self.seen.insert(fingerprint, now);
    }
}

fn normalize_level(level: &str) -> &'static str {
    match level {
        "fatal" => "fatal",
        "warning" | "warn" => "warning",
        "info" => "info",
        "debug" => "debug",
        _ => "error",
    }
}

fn scrub(input: &str, max_chars: usize) -> String {
    input
        .split_whitespace()
        .map(scrub_token)
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max_chars)
        .collect()
}

fn scrub_token(token: &str) -> String {
    if token.contains("://") {
        return "[url]".to_string();
    }
    if token.contains('@') {
        return "[redacted]".to_string();
    }
    let looks_secret = token
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .any(|run| run.len() >= 24 && run.bytes().any(|b| b.is_ascii_digit()));
    if looks_secret {
        return "[secret]".to_string();
    }

    let mut output = String::with_capacity(token.len());
    let mut digits = String::new();
    for c in token.chars().chain(std::iter::once('\0')) {
        if c.is_ascii_digit() {
            digits.push(c);
            continue;
        }
        if digits.len() >= 5 {
            output.push_str("[num]");
        } else {
            output.push_str(&digits);
        }
        digits.clear();
        if c != '\0' {
            output.push(c);
        }
    }
    output
}

fn classify_panic(message: &str) -> &'static str {
    const CATEGORIES: &[(&str, &str)] = &[
        ("Option::unwrap()", "unwrap on None"),
        ("Result::unwrap()", "unwrap on Err"),
        ("index out of bounds", "index out of bounds"),
        ("char boundary", "invalid string slice"),
        ("out of range for slice", "invalid slice range"),
        ("with overflow", "arithmetic overflow"),
        ("divide by zero", "division by zero"),
        ("already borrowed", "borrow conflict"),
        ("there is no reactor running", "missing runtime"),
    ];
    CATEGORIES
        .iter()
        .find(|(needle, _)| message.contains(needle))
        .map_or("unclassified", |(_, category)| category)
}

fn sanitize_location(location: &str) -> String {
    let path = location.replace('\\', "/");
    if let Some(index) = path.rfind("/src/") {
        return path[index + 1..].to_string();
    }
    if path.starts_with('/') || path.contains(":/") {
        return path.rsplit('/').next().unwrap_or("unknown").to_string();
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dsn_without_prefix() {
        let config = GlitchTipConfig::from_dsn("https://abc123@glitchtip.example/20").unwrap();
        assert_eq!(config.public_key, "abc123");
        assert_eq!(config.project_id, "20");
        assert_eq!(
            config.store_url.as_str(),
            "https://glitchtip.example/api/20/store/"
        );
    }

    #[test]
    fn parses_dsn_with_prefix_port_and_trailing_slash() {
        let config =
            GlitchTipConfig::from_dsn("http://abc123@glitchtip.example:8000/a/sub/20/").unwrap();
        assert_eq!(
            config.store_url.as_str(),
            "http://glitchtip.example:8000/a/sub/api/20/store/"
        );
    }

    #[test]
    fn rejects_invalid_dsns() {
        for dsn in [
            "",
            "not a url",
            "ftp://key@host/1",
            "https://host/1",
            "https://key@/",
            "https://key@host",
            "https://key@host/",
            "https://key@host/project",
            "https://key@host//sub/1",
            "https://key@host/1?x=1",
            "https://k%20y@host/1",
        ] {
            assert!(GlitchTipConfig::from_dsn(dsn).is_none(), "accepted: {dsn}");
        }
    }

    #[test]
    fn selects_primary_then_fallback_dsn() {
        let some = |value: &str| Some(value.to_string());
        assert_eq!(select_dsn(some("a"), some("b")), some("a"));
        assert_eq!(select_dsn(some("  "), some("b")), some("b"));
        assert_eq!(select_dsn(None, some("b")), some("b"));
        assert_eq!(select_dsn(some(""), None), None);
    }

    #[test]
    fn debug_redacts_secrets() {
        let dsn = "https://topsecretkey:legacypass@glitchtip.example/20";
        let debug = format!("{:?}", GlitchTipConfig::from_dsn(dsn).unwrap());
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains("topsecretkey"));
        assert!(!debug.contains("legacypass"));
        assert!(!debug.contains(dsn));
    }

    #[test]
    fn rate_limiter_allows_six_per_window() {
        let start = Instant::now();
        let mut limiter = RateLimiter::new(RATE_LIMIT_MAX, RATE_LIMIT_WINDOW);
        for _ in 0..RATE_LIMIT_MAX {
            assert!(limiter.try_acquire(start));
        }
        assert!(!limiter.try_acquire(start));
        assert!(!limiter.try_acquire(start + Duration::from_secs(59)));
        assert!(limiter.try_acquire(start + Duration::from_secs(60)));
    }

    #[test]
    fn dedup_suppresses_for_one_hour() {
        let start = Instant::now();
        let mut dedup = Deduplicator::new(DEDUP_WINDOW, DEDUP_MAX_ENTRIES);
        assert!(!dedup.is_suppressed("gemini-402", start));
        dedup.record("gemini-402".to_string(), start);
        assert!(dedup.is_suppressed("gemini-402", start + Duration::from_secs(3599)));
        assert!(!dedup.is_suppressed("other", start));
        assert!(!dedup.is_suppressed("gemini-402", start + DEDUP_WINDOW));
    }

    #[test]
    fn dedup_evicts_oldest_at_capacity() {
        let start = Instant::now();
        let mut dedup = Deduplicator::new(DEDUP_WINDOW, 2);
        dedup.record("a".to_string(), start);
        dedup.record("b".to_string(), start + Duration::from_secs(1));
        dedup.record("c".to_string(), start + Duration::from_secs(2));
        assert_eq!(dedup.seen.len(), 2);
        assert!(!dedup.seen.contains_key("a"));
    }

    #[test]
    fn scrubs_identifiers_and_keeps_status_codes() {
        assert_eq!(scrub("Gemini HTTP 402", 100), "Gemini HTTP 402");
        assert_eq!(scrub("chat=-1001234567890", 100), "chat=-[num]");
        assert_eq!(scrub("@someone https://k@h/1", 100), "[redacted] [url]");
        assert_eq!(
            scrub("123456:AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw", 100),
            "[secret]"
        );
    }

    #[test]
    fn panic_data_is_sanitized() {
        assert_eq!(
            sanitize_location("/home/someone/bot/src/main.rs:10:5"),
            "src/main.rs:10:5"
        );
        assert_eq!(
            sanitize_location("/Users/alice/src/main.rs:10:5"),
            "src/main.rs:10:5"
        );
        assert_eq!(
            sanitize_location(r"C:\Users\alice\src\main.rs:10:5"),
            "src/main.rs:10:5"
        );
        assert_eq!(sanitize_location("/home/someone/x.rs:1:1"), "x.rs:1:1");
        assert_eq!(sanitize_location("src/main.rs:1:1"), "src/main.rs:1:1");
        assert_eq!(classify_panic("private user text"), "unclassified");
    }
}
