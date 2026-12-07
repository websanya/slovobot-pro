use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use dashmap::DashMap;
use moka::sync::Cache as SyncCache;
use teloxide::payloads::SetMyCommandsSetters;
use teloxide::prelude::*;
use teloxide::types::{BotCommand as TgBotCommand, BotCommandScope};
use tokio::sync::watch;
use tracing::{info, warn};

use slovobot_pro::bot::AppState;
use slovobot_pro::bot::handlers::{handle_callback_query, handle_message};
use slovobot_pro::config::AppConfig;
use slovobot_pro::db::Database;
use slovobot_pro::observability::{Metrics, init_tracing, run_healthcheck_probe, run_http_server};
use slovobot_pro::render::QuoteRenderer;
use slovobot_pro::render::assets::AssetCache;

#[tokio::main]
async fn main() -> Result<()> {
    // nosemgrep: rust.lang.security.args.args -- argv[0] is skipped; only CLI flags --version/--healthcheck are inspected
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    if args.iter().any(|a| a == "--healthcheck") {
        let bind = std::env::var("METRICS_BIND").unwrap_or_else(|_| "127.0.0.1:9095".to_owned());
        return run_healthcheck_probe(&bind).await;
    }

    // Install aws-lc-rs as the single deterministic rustls CryptoProvider (PQC-ready 2026 default)
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    let cfg = AppConfig::load()?;
    init_tracing(&cfg.observability.log_format);
    cfg.validate_for_runtime()?;

    let cfg = Arc::new(cfg);
    let metrics = Arc::new(Metrics::default());

    let db = Database::connect_and_migrate(&cfg.database).await?;
    let db_pool_for_shutdown = db.pool().clone();

    let (http_shutdown_tx, http_shutdown_rx) = watch::channel(false);
    let http_server_task = if !cfg.observability.metrics_bind.trim().is_empty() {
        let bind = cfg.observability.metrics_bind.clone();
        let pool = db.pool().clone();
        let metrics_c = Arc::clone(&metrics);
        Some(tokio::spawn(async move {
            if let Err(err) = run_http_server(bind, pool, metrics_c, http_shutdown_rx).await {
                warn!(error = %err, "observability HTTP server exited");
            }
        }))
    } else {
        None
    };

    // Build reqwest client for Telegram (with optional HTTP/HTTPS/SOCKS5 proxy)
    let mut tg_client_builder = teloxide::net::default_reqwest_settings();
    if let Some(proxy_url) = cfg.telegram.proxy_url.as_deref() {
        info!(proxy = %redact_proxy_url(proxy_url), "configuring proxy for Telegram Bot API");
        tg_client_builder = tg_client_builder
            .proxy(reqwest::Proxy::all(proxy_url).context("invalid TELEGRAM_PROXY URL")?);
    }
    let tg_client = tg_client_builder
        .build()
        .context("failed to build Telegram HTTP client")?;
    let bot = Bot::with_client(cfg.telegram.token.clone(), tg_client);

    // General HTTP client for anekdot.ru and Twemoji PNG fetching
    let mut http_builder = reqwest::Client::builder();
    if let Some(proxy_url) = cfg.telegram.proxy_url.as_deref() {
        http_builder = http_builder
            .proxy(reqwest::Proxy::all(proxy_url).context("invalid proxy URL for HTTP client")?);
    }
    let http = http_builder
        .build()
        .context("failed to build HTTP client")?;

    // Dedicated LLM client with redirects disabled so Bearer credentials are never forwarded
    let mut llm_http_builder =
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
    if let Some(proxy_url) = cfg.telegram.proxy_url.as_deref() {
        llm_http_builder = llm_http_builder
            .proxy(reqwest::Proxy::all(proxy_url).context("invalid proxy URL for LLM client")?);
    }
    let llm_http = llm_http_builder
        .build()
        .context("failed to build LLM HTTP client")?;

    let me = bot
        .get_me()
        .await
        .context("failed to authenticate Telegram bot via getMe")?;
    let bot_username = me
        .username
        .clone()
        .unwrap_or_else(|| "slovobot_pro".to_owned());
    let bot_user_id = me.id.0 as i64;
    info!(bot_username = %bot_username, bot_user_id, "authenticated with Telegram Bot API");

    register_bot_commands(&bot, cfg.storage.rule_audio_dir.is_some()).await;

    let assets = AssetCache::new(
        cfg.storage.cache_dir.clone(),
        cfg.storage.twemoji_base_url.clone(),
        http.clone(),
    );
    if let Err(err) = assets.ensure_dirs() {
        warn!(error = %err, "failed creating cache directories (continuing)");
    }
    let assets_for_prune = assets.clone();
    tokio::spawn(async move {
        assets_for_prune
            .prune_stale_disk_files(Duration::from_secs(30 * 86_400))
            .await;
    });

    let llm_cooldowns = SyncCache::builder()
        .max_capacity(10_000)
        .time_to_live(Duration::from_secs(cfg.llm.user_cooldown_secs.max(1)))
        .build();

    let state = AppState {
        cfg: Arc::clone(&cfg),
        db,
        http,
        llm_http,
        renderer: QuoteRenderer::new(cfg.quotes.max_render_workers),
        assets,
        metrics,
        bot_username: Arc::new(bot_username),
        bot_user_id,
        llm_cooldowns,
        dm_forward_batches: Arc::new(DashMap::new()),
    };

    let handler = dptree::entry()
        .branch(Update::filter_message().endpoint(handle_message))
        .branch(Update::filter_callback_query().endpoint(handle_callback_query));

    info!("starting slovobot-pro long-polling dispatcher");
    let mut dispatcher = Dispatcher::builder(bot, handler)
        .dependencies(dptree::deps![state])
        .build();
    let shutdown_token = dispatcher.shutdown_token();

    tokio::spawn(async move {
        wait_for_shutdown_signal().await;
        info!("shutdown signal received; draining Telegram dispatcher and HTTP server");
        let _ = http_shutdown_tx.send(true);
        if let Err(err) = shutdown_token.shutdown() {
            warn!(error = ?err, "dispatcher shutdown token already triggered");
        }
    });

    dispatcher.dispatch().await;

    if let Some(task) = http_server_task {
        let _ = tokio::time::timeout(Duration::from_secs(3), task).await;
    }
    db_pool_for_shutdown.close().await;

    info!("slovobot-pro shut down cleanly");
    Ok(())
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut sigterm) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = sigterm.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn register_bot_commands(bot: &Bot, rule_enabled: bool) {
    let group_cmds = vec![
        TgBotCommand::new("commands", "Список всех команд"),
        TgBotCommand::new("stat", "Статистика чата"),
        TgBotCommand::new("me", "Моя активность и лексикон"),
        TgBotCommand::new("top", "Топ-100 слов чата"),
        TgBotCommand::new("q", "Сделать цитату-стикер"),
        TgBotCommand::new("qs", "Сохранить цитату в стикерпак"),
        TgBotCommand::new("qd", "Удалить стикер из пака"),
        TgBotCommand::new("qsettings", "Настройки цитат"),
        TgBotCommand::new("toxic", "Кто токсик чата"),
        TgBotCommand::new("nofuck_challenge", "Вызов «Без мата»"),
        TgBotCommand::new("rating", "Рейтинг репутации"),
        TgBotCommand::new("rating_commands", "Слова и эмодзи рейтинга"),
        TgBotCommand::new("rating_switch", "Уведомления о репутации"),
        TgBotCommand::new("rating_mute", "Скрыть упоминания рейтинга"),
        TgBotCommand::new("anek", "Анекдот с anekdot.ru"),
        TgBotCommand::new("ia", "Анекдот от нейросети"),
        TgBotCommand::new("gif", "Одобренная гифка"),
        TgBotCommand::new("gfi", "Непросмотренная гифка"),
        TgBotCommand::new("gif_off", "Вкл/выкл гифки (админ)"),
        TgBotCommand::new("sfi", "Неоцененный стикер"),
        TgBotCommand::new("sif", "Часто используемый стикер"),
    ];

    if let Err(err) = bot
        .set_my_commands(group_cmds)
        .scope(BotCommandScope::AllGroupChats)
        .await
    {
        warn!(error = %err, "failed registering group bot commands");
    }

    let mut dm_cmds = vec![
        TgBotCommand::new("commands", "Список команд"),
        TgBotCommand::new("me", "Моя глобальная статистика"),
        TgBotCommand::new("top", "Мои топ-100 слов"),
        TgBotCommand::new("qsettings", "Настройки цитат"),
        TgBotCommand::new("anek", "Анекдот с anekdot.ru"),
        TgBotCommand::new("ia", "Анекдот от нейросети"),
    ];
    if rule_enabled {
        dm_cmds.push(TgBotCommand::new("rule", "Выпуск «Говорим по-русски»"));
    }

    if let Err(err) = bot
        .set_my_commands(dm_cmds)
        .scope(BotCommandScope::AllPrivateChats)
        .await
    {
        warn!(error = %err, "failed registering DM bot commands");
    }
}

fn redact_proxy_url(raw: &str) -> String {
    match url::Url::parse(raw) {
        Ok(mut u) => {
            if !u.username().is_empty() || u.password().is_some() {
                let _ = u.set_username("***");
                let _ = u.set_password(Some("***"));
            }
            u.to_string()
        }
        Err(_) => "<redacted-proxy>".to_owned(),
    }
}
