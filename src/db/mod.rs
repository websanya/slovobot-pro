pub mod anek;
pub mod archive;
pub mod media_pool;
pub mod nofuck;
pub mod quotes;
pub mod rep;
pub mod stats;
pub mod toxic;

use std::time::Duration;

use anyhow::{Context, Result};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tracing::{info, warn};

use crate::config::DatabaseConfig;

#[derive(Clone)]
pub struct Database {
    pool: PgPool,
}

impl Database {
    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub async fn connect_and_migrate(cfg: &DatabaseConfig) -> Result<Self> {
        let mut last_err = None;
        for attempt in 1..=10 {
            match PgPoolOptions::new()
                .max_connections(cfg.max_connections)
                .acquire_timeout(Duration::from_secs(cfg.acquire_timeout_secs))
                .connect(&cfg.url)
                .await
            {
                Ok(pool) => {
                    info!(attempt, "connected to PostgreSQL");
                    let db = Self { pool };
                    db.migrate().await?;
                    return Ok(db);
                }
                Err(err) => {
                    warn!(attempt, error = %err, "waiting for PostgreSQL to become ready");
                    last_err = Some(err);
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        }
        Err(last_err
            .map(anyhow::Error::from)
            .unwrap_or_else(|| anyhow::anyhow!("PostgreSQL connection failed")))
        .context("failed to connect to PostgreSQL after retries")
    }

    pub async fn migrate(&self) -> Result<()> {
        sqlx::migrate!("./migrations")
            .run(&self.pool)
            .await
            .context("failed to apply PostgreSQL migrations")?;
        rep::seed_default_triggers(&self.pool)
            .await
            .context("failed to seed default reputation triggers")?;
        Ok(())
    }
}
