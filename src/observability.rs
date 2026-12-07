use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::Result;
use sqlx::PgPool;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, watch};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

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
    pub llm_requests_total: AtomicU64,
    pub llm_errors_total: AtomicU64,
}

impl Metrics {
    pub fn render_prometheus(&self, pool: &PgPool) -> String {
        let pool_size = pool.size();
        let pool_idle = pool.num_idle();
        format!(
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
                "# TYPE slovobot_quote_render_duration_ms_sum counter\n",
                "slovobot_quote_render_duration_ms_sum {}\n",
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
            self.quote_render_ms_sum.load(Ordering::Relaxed),
            self.llm_requests_total.load(Ordering::Relaxed),
            self.llm_errors_total.load(Ordering::Relaxed),
            pool_size,
            pool_idle,
        )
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
        let accepted = tokio::select! {
            res = listener.accept() => res,
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    info!("observability HTTP server shutting down");
                    break;
                }
                continue;
            }
        };
        let (mut stream, _) = match accepted {
            Ok(pair) => pair,
            Err(err) => {
                warn!(error = %err, "failed to accept observability connection");
                continue;
            }
        };
        let Ok(permit) = conn_limit.clone().try_acquire_owned() else {
            let _ = stream
                .write_all(
                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
            continue;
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
            let path = parts.next().unwrap_or("/");

            let (status, content_type, body) = if method != "GET" {
                (
                    "405 Method Not Allowed",
                    "text/plain; charset=utf-8",
                    "method not allowed\n".to_owned(),
                )
            } else {
                match path {
                    "/healthz" => match tokio::time::timeout(
                        Duration::from_secs(2),
                        sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(&pool),
                    )
                    .await
                    {
                        Ok(Ok(1)) => (
                            "200 OK",
                            "application/json",
                            "{\"status\":\"ok\"}\n".to_owned(),
                        ),
                        _ => (
                            "503 Service Unavailable",
                            "application/json",
                            "{\"status\":\"degraded\"}\n".to_owned(),
                        ),
                    },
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
