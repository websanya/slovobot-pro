pub mod commands;
pub mod handlers;
pub mod quote_handler;
pub mod telegram;

use std::sync::Arc;
use std::time::Instant;

use dashmap::DashMap;
use moka::sync::Cache as SyncCache;

use crate::config::AppConfig;
use crate::db::Database;
use crate::observability::Metrics;
use crate::render::QuoteRenderer;
use crate::render::assets::AssetCache;

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<AppConfig>,
    pub db: Database,
    pub http: reqwest::Client,
    pub llm_http: reqwest::Client,
    pub renderer: QuoteRenderer,
    pub assets: AssetCache,
    pub metrics: Arc<Metrics>,
    pub bot_username: Arc<String>,
    pub bot_user_id: i64,
    pub llm_cooldowns: SyncCache<i64, Instant>,
    pub dm_forward_batches: Arc<DashMap<(i64, i64), quote_handler::PendingForwardBatch>>,
}
