use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::Result;
use sqlx::PgPool;
use teloxide::RequestError;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, watch};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

use crate::error::AppError;

const QUOTE_RENDER_BUCKET_BOUNDS_MS: &[u64] = &[25, 50, 100, 150, 250, 400, 600, 1000, 2000, 5000];

#[derive(Debug, Default)]
pub struct Metrics {
    pub updates_total: AtomicU64,
    pub commands_total: AtomicU64,
    pub messages_archived_total: AtomicU64,
    pub rep_changes_total: AtomicU64,
    pub toxic_events_total: AtomicU64,
    pub nofuck_violations_total: AtomicU64,
    pub quotes_rendered_total: AtomicU64,
    pub quotes_failed_total: AtomicU64,
    pub quote_render_ms_sum: AtomicU64,
    quote_render_buckets: [AtomicU64; QUOTE_RENDER_BUCKET_BOUNDS_MS.len()],
    quote_render_overflow: AtomicU64,
    pub telegram_api_errors_total: AtomicU64,
    pub telegram_api_429_total: AtomicU64,
    pub telegram_api_network_errors_total: AtomicU64,
    pub llm_requests_total: AtomicU64,
    pub llm_errors_total: AtomicU64,
    ready: AtomicBool,
}

impl Metrics {
    pub fn record_quote_render_ms(&self, ms: u64) {
        let index = QUOTE_RENDER_BUCKET_BOUNDS_MS.partition_point(|&bound| bound < ms);
        self.quote_render_buckets
            .get(index)
            .unwrap_or(&self.quote_render_overflow)
            .fetch_add(1, Ordering::Relaxed);
        self.quote_render_ms_sum.fetch_add(ms, Ordering::Relaxed);
        self.quotes_rendered_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_quote_render_failure(&self) {
        self.quotes_failed_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_telegram_error(&self, err: &RequestError) {
        self.telegram_api_errors_total
            .fetch_add(1, Ordering::Relaxed);
        match err {
            RequestError::RetryAfter(_) => {
                self.telegram_api_429_total.fetch_add(1, Ordering::Relaxed)
            }
            RequestError::Network(_) => self
                .telegram_api_network_errors_total
                .fetch_add(1, Ordering::Relaxed),
            _ => return,
        };
    }

    pub fn record_app_error(&self, err: &AppError) {
        if let AppError::Telegram(err) = err {
            self.record_telegram_error(err);
        }
    }

    pub fn set_ready(&self, ready: bool) {
        self.ready.store(ready, Ordering::Relaxed);
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Relaxed)
    }

    pub fn render_prometheus(&self, pool: &PgPool) -> String {
        let pool_size = pool.size();
        let pool_idle = pool.num_idle();
        let mut output = format!(
            concat!(
                "# TYPE slovobot_updates_total counter\n",
                "slovobot_updates_total {}\n",
                "# TYPE slovobot_commands_total counter\n",
                "slovobot_commands_total {}\n",
                "# TYPE slovobot_messages_archived_total counter\n",
                "slovobot_messages_archived_total {}\n",
                "# TYPE slovobot_rep_changes_total counter\n",
                "slovobot_rep_changes_total {}\n",
                "# TYPE slovobot_toxic_events_total counter\n",
                "slovobot_toxic_events_total {}\n",
                "# TYPE slovobot_nofuck_violations_total counter\n",
                "slovobot_nofuck_violations_total {}\n",
                "# TYPE slovobot_quotes_rendered_total counter\n",
                "slovobot_quotes_rendered_total {}\n",
                "# TYPE slovobot_quotes_failed_total counter\n",
                "slovobot_quotes_failed_total {}\n",
                "# TYPE slovobot_telegram_api_errors_total counter\n",
                "slovobot_telegram_api_errors_total {}\n",
                "# TYPE slovobot_telegram_api_429_total counter\n",
                "slovobot_telegram_api_429_total {}\n",
                "# TYPE slovobot_telegram_api_network_errors_total counter\n",
                "slovobot_telegram_api_network_errors_total {}\n",
                "# TYPE slovobot_ready gauge\n",
                "slovobot_ready {}\n",
                "# TYPE slovobot_llm_requests_total counter\n",
                "slovobot_llm_requests_total {}\n",
                "# TYPE slovobot_llm_errors_total counter\n",
                "slovobot_llm_errors_total {}\n",
                "# TYPE slovobot_db_pool_connections gauge\n",
                "slovobot_db_pool_connections {}\n",
                "# TYPE slovobot_db_pool_idle gauge\n",
                "slovobot_db_pool_idle {}\n",
            ),
            self.updates_total.load(Ordering::Relaxed),
            self.commands_total.load(Ordering::Relaxed),
            self.messages_archived_total.load(Ordering::Relaxed),
            self.rep_changes_total.load(Ordering::Relaxed),
            self.toxic_events_total.load(Ordering::Relaxed),
            self.nofuck_violations_total.load(Ordering::Relaxed),
            self.quotes_rendered_total.load(Ordering::Relaxed),
            self.quotes_failed_total.load(Ordering::Relaxed),
            self.telegram_api_errors_total.load(Ordering::Relaxed),
            self.telegram_api_429_total.load(Ordering::Relaxed),
            self.telegram_api_network_errors_total
                .load(Ordering::Relaxed),
            u8::from(self.is_ready()),
            self.llm_requests_total.load(Ordering::Relaxed),
            self.llm_errors_total.load(Ordering::Relaxed),
            pool_size,
            pool_idle,
        );
        output.push_str("# TYPE slovobot_quote_render_duration_ms histogram\n");
        let mut count = 0;
        for (bound, bucket) in QUOTE_RENDER_BUCKET_BOUNDS_MS
            .iter()
            .zip(&self.quote_render_buckets)
        {
            count += bucket.load(Ordering::Relaxed);
            writeln!(
                output,
                "slovobot_quote_render_duration_ms_bucket{{le=\"{bound}\"}} {count}"
            )
            .expect("writing to a String cannot fail");
        }
        count += self.quote_render_overflow.load(Ordering::Relaxed);
        writeln!(
            output,
            concat!(
                "slovobot_quote_render_duration_ms_bucket{{le=\"+Inf\"}} {count}\n",
                "slovobot_quote_render_duration_ms_sum {sum}\n",
                "slovobot_quote_render_duration_ms_count {count}",
            ),
            count = count,
            sum = self.quote_render_ms_sum.load(Ordering::Relaxed),
        )
        .expect("writing to a String cannot fail");
        output
    }
}

pub fn init_tracing(log_format: &str) {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,slovobot_pro=info"));
    if log_format.eq_ignore_ascii_case("pretty") {
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_target(true)
            .init();
    } else {
        tracing_subscriber::fmt()
            .json()
            .with_env_filter(filter)
            .with_current_span(false)
            .with_span_list(false)
            .init();
    }
}

pub async fn run_http_server(
    bind: String,
    pool: PgPool,
    metrics: Arc<Metrics>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<()> {
    let listener = TcpListener::bind(&bind).await?;
    let conn_limit = Arc::new(Semaphore::new(16));
    info!(bind = %bind, "observability HTTP server listening");

    loop {
        if *shutdown_rx.borrow_and_update() {
            info!("observability HTTP server shutting down");
            break;
        }
        let accepted = tokio::select! {
            biased;
            result = shutdown_rx.changed() => {
                if result.is_err() || *shutdown_rx.borrow() {
                    info!("observability HTTP server shutting down");
                    break;
                }
                continue;
            },
            res = async {
                let permit = conn_limit.clone().acquire_owned().await
                    .expect("connection semaphore stays open");
                listener.accept().await.map(|(stream, _)| (stream, permit))
            } => res,
        };
        let (mut stream, permit) = match accepted {
            Ok(pair) => pair,
            Err(err) => {
                warn!(error = %err, "failed to accept observability connection");
                continue;
            }
        };
        let pool = pool.clone();
        let metrics = Arc::clone(&metrics);
        tokio::spawn(async move {
            let _permit = permit;
            let mut buf = [0u8; 1024];
            let n = match tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf)).await
            {
                Ok(Ok(n)) if n > 0 => n,
                _ => return,
            };
            let req = String::from_utf8_lossy(&buf[..n]);
            let first_line = req.lines().next().unwrap_or("");
            let mut parts = first_line.split_whitespace();
            let method = parts.next().unwrap_or("");
            let raw_path = parts.next().unwrap_or("/");
            let path = raw_path.split('?').next().unwrap_or(raw_path);

            let (status, content_type, body) = if method != "GET" {
                (
                    "405 Method Not Allowed",
                    "text/plain; charset=utf-8",
                    "method not allowed\n".to_owned(),
                )
            } else {
                match path {
                    "/livez" => (
                        "200 OK",
                        "application/json",
                        "{\"status\":\"alive\"}\n".to_owned(),
                    ),
                    "/readyz" | "/healthz" => {
                        let db_ok = matches!(
                            tokio::time::timeout(
                                Duration::from_secs(2),
                                sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(&pool),
                            )
                            .await,
                            Ok(Ok(1))
                        );
                        let telegram_ready = metrics.is_ready();
                        let (status, body) = match (path, db_ok, telegram_ready) {
                            ("/healthz", true, _) => ("200 OK", "{\"status\":\"ok\"}\n".to_owned()),
                            ("/healthz", false, _) => (
                                "503 Service Unavailable",
                                "{\"status\":\"degraded\"}\n".to_owned(),
                            ),
                            (_, true, true) => ("200 OK", "{\"status\":\"ready\"}\n".to_owned()),
                            _ => (
                                "503 Service Unavailable",
                                format!(
                                    "{{\"status\":\"not_ready\",\"telegram_ready\":{telegram_ready},\"db_ok\":{db_ok}}}\n"
                                ),
                            ),
                        };
                        (status, "application/json", body)
                    }
                    "/metrics" => (
                        "200 OK",
                        "text/plain; version=0.0.4; charset=utf-8",
                        metrics.render_prometheus(&pool),
                    ),
                    _ => (
                        "404 Not Found",
                        "text/plain; charset=utf-8",
                        "not found\n".to_owned(),
                    ),
                }
            };

            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            match tokio::time::timeout(Duration::from_secs(2), stream.write_all(resp.as_bytes()))
                .await
            {
                Ok(Ok(())) => {}
                Ok(Err(err)) => error!(error = %err, "failed to write observability response"),
                Err(_) => warn!("timed out writing observability response"),
            }
        });
    }

    // Drain in-flight observability connections briefly before exit
    let _ = tokio::time::timeout(Duration::from_secs(2), conn_limit.acquire_many(16)).await;
    Ok(())
}

pub async fn run_healthcheck_probe(bind: &str) -> Result<()> {
    let target = if let Some(rest) = bind.strip_prefix("0.0.0.0:") {
        format!("127.0.0.1:{rest}")
    } else if bind.is_empty() {
        "127.0.0.1:9095".to_owned()
    } else {
        bind.to_owned()
    };
    tokio::time::timeout(Duration::from_secs(4), async move {
        let mut stream = tokio::net::TcpStream::connect(&target).await?;
        stream
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await?;
        let mut resp = Vec::new();
        stream.take(4096).read_to_end(&mut resp).await?;
        let text = String::from_utf8_lossy(&resp);
        if text.starts_with("HTTP/1.1 200") {
            Ok(())
        } else {
            anyhow::bail!(
                "unhealthy response from {target}: {}",
                text.lines().next().unwrap_or("")
            );
        }
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::postgres::PgPoolOptions;
    use teloxide::{ApiError, types::Seconds};

    fn lazy_pool() -> PgPool {
        PgPoolOptions::new()
            .connect_lazy("postgres://unused@localhost/unused")
            .unwrap()
    }

    #[tokio::test]
    async fn quote_render_histogram_includes_bounds_and_overflow() {
        let metrics = Metrics::default();
        for ms in [0, 25, 26, 50, 5000, 5001] {
            metrics.record_quote_render_ms(ms);
        }
        metrics.record_quote_render_failure();

        let output = metrics.render_prometheus(&lazy_pool());
        assert!(output.contains("# TYPE slovobot_quote_render_duration_ms histogram\n"));
        let buckets: Vec<_> = output
            .lines()
            .filter_map(|line| line.strip_prefix("slovobot_quote_render_duration_ms_bucket"))
            .collect();
        assert_eq!(
            buckets,
            [
                "{le=\"25\"} 2",
                "{le=\"50\"} 4",
                "{le=\"100\"} 4",
                "{le=\"150\"} 4",
                "{le=\"250\"} 4",
                "{le=\"400\"} 4",
                "{le=\"600\"} 4",
                "{le=\"1000\"} 4",
                "{le=\"2000\"} 4",
                "{le=\"5000\"} 5",
                "{le=\"+Inf\"} 6",
            ]
        );
        assert!(output.contains("slovobot_quote_render_duration_ms_sum 10102\n"));
        assert!(output.contains("slovobot_quote_render_duration_ms_count 6\n"));
        assert!(output.contains("slovobot_quotes_rendered_total 6\n"));
        assert!(output.contains("slovobot_quotes_failed_total 1\n"));
    }

    #[tokio::test]
    async fn telegram_errors_are_classified() {
        let metrics = Metrics::default();
        let retry = RequestError::RetryAfter(Seconds::from_seconds(1));
        let network = reqwest::Client::new()
            .get("invalid URL")
            .send()
            .await
            .unwrap_err();
        metrics.record_telegram_error(&retry);
        metrics.record_telegram_error(&network.into());
        metrics.record_telegram_error(&RequestError::Api(ApiError::Unknown("test".into())));
        metrics.record_app_error(&AppError::Telegram(retry));
        metrics.record_app_error(&AppError::Config("test".into()));

        let output = metrics.render_prometheus(&lazy_pool());
        assert!(output.contains("slovobot_telegram_api_errors_total 4\n"));
        assert!(output.contains("slovobot_telegram_api_429_total 2\n"));
        assert!(output.contains("slovobot_telegram_api_network_errors_total 1\n"));
    }

    #[tokio::test]
    async fn readiness_gauge_tracks_state() {
        let metrics = Metrics::default();
        let pool = lazy_pool();
        assert!(
            metrics
                .render_prometheus(&pool)
                .contains("slovobot_ready 0\n")
        );
        metrics.set_ready(true);
        assert!(
            metrics
                .render_prometheus(&pool)
                .contains("slovobot_ready 1\n")
        );
        metrics.set_ready(false);
        assert!(
            metrics
                .render_prometheus(&pool)
                .contains("slovobot_ready 0\n")
        );
    }
}
