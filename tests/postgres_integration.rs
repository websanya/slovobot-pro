#[path = "common/anek_mock.rs"]
mod anek_mock;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use chrono::{DateTime, Duration, Utc};
use moka::sync::Cache;
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use teloxide::prelude::*;
use teloxide::types::ChatMemberUpdated;

use slovobot_pro::bot::handlers::{handle_edited_message, handle_message, handle_my_chat_member};
use slovobot_pro::bot::{AppBot, AppState, ChatMeta};
use slovobot_pro::config::{AppConfig, ReputationConfig, ToxicConfig};
use slovobot_pro::db::Database;
use slovobot_pro::db::anek;
use slovobot_pro::db::archive::{self, EditedMessage, NewMessage};
use slovobot_pro::db::media_pool;
use slovobot_pro::db::nofuck::{self, ChallengeStartOutcome};
use slovobot_pro::db::quotes::{self, LinkPackOutcome, QuoteSettings};
use slovobot_pro::db::rep::{self, RepChangeOutcome, TriggerEditOp};
use slovobot_pro::db::stats::{self as db_stats, CounterIncrement};
use slovobot_pro::db::toxic::{self, PassiveToxicOutcome, ToxicNominationOutcome};
use slovobot_pro::features::reputation::match_rep_trigger;
use slovobot_pro::features::text::tokenize_words;
use slovobot_pro::render::{QuoteEntity, QuoteEntityKind, QuoteRenderer, assets::AssetCache};

async fn maybe_test_db() -> Option<Database> {
    let url = std::env::var("DATABASE_URL").ok()?;
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect(&url)
        .await
        .expect("connect to test PostgreSQL");
    let db = Database::from_pool(pool);
    db.migrate().await.expect("run migrations");
    Some(db)
}

#[tokio::test]
async fn anek_category_buffers_keep_freshness_and_archive_isolation() {
    use slovobot_pro::features::jokes::{
        AnekCategory, AnekRequest, anek_search_cache, get_anekdot,
    };
    use slovobot_pro::observability::Metrics;
    use tokio_util::task::TaskTracker;

    let Some(db) = maybe_test_db().await else {
        return;
    };
    let connection_options = db.pool().connect_options();
    let isolated_pool = PgPoolOptions::new()
        .max_connections(1)
        .after_connect(|conn, _| {
            Box::pin(async move {
                sqlx::query("CREATE TEMP TABLE anek_cache (LIKE anek_cache INCLUDING ALL)")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect_with(connection_options.as_ref().clone())
        .await
        .unwrap();
    let pool = &isolated_pool;
    let shared = ("Один анекдот в двух категориях".to_owned(), None);
    assert_eq!(
        anek::store_jokes(pool, "random", std::slice::from_ref(&shared))
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        anek::store_jokes(pool, "random", std::slice::from_ref(&shared))
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        anek::store_jokes(pool, "fresh", &[shared.clone(), shared.clone()])
            .await
            .unwrap(),
        1
    );
    sqlx::query(
        "UPDATE anek_cache SET fetched_at = NOW() - INTERVAL '7 hours' WHERE category = 'fresh'",
    )
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(
        anek::store_jokes(pool, "fresh", &[(" ".to_owned(), None)])
            .await
            .unwrap(),
        0
    );
    let stale = anek::count_category_buffer(pool, "fresh", 6).await.unwrap();
    assert_eq!((stale.unserved, stale.fresh_unserved), (1, 0));
    assert!(
        anek::store_jokes(pool, "other", std::slice::from_ref(&shared))
            .await
            .is_err()
    );

    const FRESH: &str = r#"<div class="topicbox" data-id="500010"><div class="text">Новый выпуск анекдотов</div></div>"#;
    const BEST: &str = r#"<div class="topicbox" data-id="500011"><div class="text">Лучший анекдот за год</div></div>"#;
    const WEEK: &str = r#"<div class="topicbox" data-id="500013"><div class="text">Лучший анекдот за неделю</div></div>"#;
    const MONTH: &str = r#"<div class="topicbox" data-id="500015"><div class="text">Лучший анекдот за месяц</div></div>"#;
    const RANDOM: &str = r#"<div class="topicbox" data-id="500014"><div class="text">Случайный анекдот из нового запаса</div></div>"#;
    const OLD: &str = r#"<div class="topicbox" data-id="500012"><div class="text">Анекдот из старого выпуска</div></div>"#;
    let mock = anek_mock::AnekMock::start(&[
        ("/release/anekdot/day/", 500, ""),
        ("/release/anekdot/day/", 200, FRESH),
        ("/release/anekdot/week/", 200, ""),
        ("/release/anekdot/month/", 200, ""),
        ("/release/anekdot/year/", 200, BEST),
        ("/release/anekdot/week/", 200, WEEK),
        ("/release/anekdot/week/", 200, WEEK),
        ("/release/anekdot/week/", 200, WEEK),
        ("/release/anekdot/month/", 200, MONTH),
        ("/release/anekdot/year/*", 200, OLD),
        ("/random/anekdot/", 200, RANDOM),
        ("/release/anekdot/day/", 200, FRESH),
    ])
    .await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let tasks = TaskTracker::new();
    let metrics = Arc::new(Metrics::default());
    let cache = anek_search_cache();
    let get = |category| {
        get_anekdot(
            pool,
            &http,
            &metrics,
            &tasks,
            &cache,
            &mock.base_url,
            AnekRequest::Category(category),
        )
    };

    assert_eq!(
        get(AnekCategory::Fresh).await.unwrap().unwrap().body,
        shared.0
    );
    assert_eq!(
        get(AnekCategory::Fresh).await.unwrap().unwrap().body,
        "Новый выпуск анекдотов"
    );
    assert_eq!(
        get(AnekCategory::Best).await.unwrap().unwrap().body,
        "Лучший анекдот за год"
    );
    sqlx::query("UPDATE anek_cache SET serve_count = 0, fetched_at = NOW() - INTERVAL '25 hours' WHERE category = 'best'")
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(
        get(AnekCategory::Best).await.unwrap().unwrap().body,
        "Лучший анекдот за неделю"
    );
    assert_eq!(
        get(AnekCategory::Best).await.unwrap().unwrap().body,
        "Лучший анекдот за год"
    );
    assert_eq!(
        get(AnekCategory::Best).await.unwrap().unwrap().body,
        "Лучший анекдот за месяц"
    );
    assert_eq!(
        get(AnekCategory::Old).await.unwrap().unwrap().body,
        "Анекдот из старого выпуска"
    );
    assert_eq!(
        anek::pop_lru_joke(pool, "random")
            .await
            .unwrap()
            .unwrap()
            .body,
        shared.0
    );
    assert_eq!(
        get(AnekCategory::Random).await.unwrap().unwrap().body,
        "Случайный анекдот из нового запаса"
    );
    let fresh_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM anek_cache WHERE category = 'fresh'")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(fresh_rows, 1);

    let unseen = ("Анекдот в запасе дневного выпуска".to_owned(), None);
    anek::store_jokes(pool, "fresh", std::slice::from_ref(&unseen))
        .await
        .unwrap();
    assert_eq!(
        get(AnekCategory::Fresh).await.unwrap().unwrap().body,
        unseen.0
    );
    tasks.close();
    tokio::time::timeout(std::time::Duration::from_secs(5), tasks.wait())
        .await
        .unwrap();
    let served_fresh = anek::count_category_buffer(pool, "fresh", 6).await.unwrap();
    assert_eq!((served_fresh.unserved, served_fresh.fresh_unserved), (0, 0));
    mock.finish().await;

    let duplicate = ("Новый выпуск анекдотов".to_owned(), None);
    assert_eq!(
        anek::store_jokes(pool, "fresh", &[duplicate])
            .await
            .unwrap(),
        1
    );
    let url: Option<String> = sqlx::query_scalar(
        "SELECT source_url FROM anek_cache WHERE category = 'fresh' AND content_hash = $1",
    )
    .bind(anek::hash_joke("Новый выпуск анекдотов"))
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(url.as_deref(), Some("https://www.anekdot.ru/id/500010/"));

    let week = ("Лучший анекдот за неделю".to_owned(), None);
    sqlx::query("UPDATE anek_cache SET serve_count = 0, fetched_at = NOW() - INTERVAL '25 hours' WHERE category = 'best' AND content_hash = $1")
        .bind(anek::hash_joke(&week.0))
        .execute(pool)
        .await
        .unwrap();
    let before = anek::count_category_buffer(pool, "best", 24).await.unwrap();
    assert_eq!((before.unserved, before.fresh_unserved), (1, 0));
    anek::store_jokes(pool, "best", &[week]).await.unwrap();
    let after = anek::count_category_buffer(pool, "best", 24).await.unwrap();
    assert_eq!((after.unserved, after.fresh_unserved), (1, 1));
}

#[tokio::test]
async fn full_postgres_integration_suite() {
    let Some(db) = maybe_test_db().await else {
        eprintln!("DATABASE_URL not set; skipping Postgres integration test");
        return;
    };
    let pool = db.pool();

    // Clean test chats (negative IDs in isolated range)
    let chat_id = -1009990001i64;
    let alice = 900001i64;
    let bob = 900002i64;
    let carol = 900003i64;

    sqlx::query("DELETE FROM chats WHERE chat_id = $1")
        .bind(chat_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM messages WHERE chat_id = $1")
        .bind(chat_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM user_chat_counters WHERE chat_id = $1")
        .bind(chat_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM word_stats WHERE chat_id = $1")
        .bind(chat_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM chat_word_stats WHERE chat_id = $1")
        .bind(chat_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM rep_balances WHERE chat_id = $1")
        .bind(chat_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM rep_cooldowns WHERE chat_id = $1")
        .bind(chat_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM rep_triggers WHERE chat_id = $1")
        .bind(chat_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM toxic_state WHERE chat_id = $1")
        .bind(chat_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM toxic_user_stats WHERE chat_id = $1")
        .bind(chat_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM nofuck_challenges WHERE chat_id = $1")
        .bind(chat_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM quote_settings WHERE scope_id = $1")
        .bind(chat_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM sticker_packs WHERE chat_id = $1")
        .bind(chat_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM forum_topics WHERE chat_id = $1")
        .bind(chat_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM sticker_usage WHERE chat_id = $1")
        .bind(chat_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM media_pool WHERE source_chat_id IN ($1, $2)")
        .bind(chat_id)
        .bind(chat_id - 1)
        .execute(pool)
        .await
        .unwrap();

    // 1. Chats & Users
    archive::upsert_chat(
        pool,
        chat_id,
        "supergroup",
        Some("Test Rust Group"),
        None,
        true,
        false,
    )
    .await
    .unwrap();
    archive::upsert_user(pool, alice, Some("alice"), "Алиса", None, false)
        .await
        .unwrap();
    archive::upsert_user(pool, bob, Some("bob"), "Боб", Some("Тестов"), false)
        .await
        .unwrap();
    archive::upsert_user(pool, carol, Some("carol"), "Каролина", None, false)
        .await
        .unwrap();

    // 2. Indefinite message archive and Forum topic isolation for /q N and /q -N
    let now = Utc::now();
    let topic_id = 4349;
    let msgs = [
        (
            100,
            Some(topic_id),
            alice,
            Some(topic_id),
            "Корневое обсуждение Rust",
            true,
        ), // forum root
        (
            101,
            Some(topic_id),
            bob,
            Some(100),
            "Полностью согласен про Rust!",
            true,
        ),
        (
            102,
            Some(topic_id),
            carol,
            Some(101),
            "И Postgres 19 отличный выбор",
            true,
        ),
        (
            103,
            Some(topic_id),
            alice,
            Some(topic_id),
            "Отдельная тема без ответов",
            true,
        ), // must NOT merge with 100!
    ];

    for (mid, tid, uid, reply_to, txt, is_topic) in msgs {
        archive::insert_message(
            pool,
            &NewMessage {
                chat_id,
                message_id: mid,
                message_thread_id: tid,
                user_id: Some(uid),
                sender_chat_id: None,
                sender_name_cache: None,
                reply_to_message_id: reply_to,
                forward_origin: None,
                text: Some(txt),
                entities: None,
                media_type: "text",
                file_id: None,
                file_unique_id: None,
                media_group_id: None,
                special_payload: None,
                is_topic_message: is_topic,
                created_at: now - Duration::minutes(10),
            },
        )
        .await
        .unwrap();
    }

    let fwd = archive::get_messages_forward(pool, chat_id, 100, true, Some(topic_id), 3)
        .await
        .unwrap();
    assert_eq!(
        fwd.iter().map(|m| m.message_id).collect::<Vec<_>>(),
        vec![100, 101, 102]
    );

    let bwd = archive::get_messages_backward(pool, chat_id, 102, true, Some(topic_id), 3)
        .await
        .unwrap();
    assert_eq!(
        bwd.iter().map(|m| m.message_id).collect::<Vec<_>>(),
        vec![100, 101, 102]
    );

    // Forum General-topic isolation: NULL thread messages must NOT leak named-topic messages
    archive::insert_message(
        pool,
        &NewMessage {
            chat_id,
            message_id: 99,
            message_thread_id: None,
            user_id: Some(alice),
            sender_chat_id: None,
            sender_name_cache: None,
            reply_to_message_id: None,
            forward_origin: None,
            text: Some("Сообщение в General"),
            entities: None,
            media_type: "text",
            file_id: None,
            file_unique_id: None,
            media_group_id: None,
            special_payload: None,
            is_topic_message: false,
            created_at: now - Duration::minutes(12),
        },
    )
    .await
    .unwrap();
    let general_only = archive::get_messages_forward(pool, chat_id, 99, true, None, 10)
        .await
        .unwrap();
    assert_eq!(
        general_only
            .iter()
            .map(|m| m.message_id)
            .collect::<Vec<_>>(),
        vec![99],
        "Forum General topic /q N must not leak named-topic messages"
    );

    // 2b. Single-RTT atomic idempotent ingestion (duplicate redelivery must not double-count!)
    let (idem_tokens, idem_wc) = tokenize_words("идемпотентность postgres девятнадцать", 4);
    let idem_inc = CounterIncrement {
        word_count: idem_wc,
        char_count: 35,
        emoji_count: 0,
        is_command: false,
        media_type: "text".to_owned(),
        is_reply: false,
        is_forward: false,
        ..Default::default()
    };
    let idem_msg = NewMessage {
        chat_id,
        message_id: 777,
        message_thread_id: None,
        user_id: Some(carol),
        sender_chat_id: None,
        sender_name_cache: Some("Каролина"),
        reply_to_message_id: None,
        forward_origin: None,
        text: Some("идемпотентность postgres девятнадцать"),
        entities: None,
        media_type: "text",
        file_id: None,
        file_unique_id: None,
        media_group_id: None,
        special_payload: None,
        is_topic_message: false,
        created_at: now,
    };
    assert!(
        db_stats::ingest_message_and_analytics(
            pool,
            &idem_msg,
            Some(carol),
            &idem_inc,
            &idem_tokens,
            true,
        )
        .await
        .unwrap()
    );
    assert!(
        !db_stats::ingest_message_and_analytics(
            pool,
            &idem_msg,
            Some(carol),
            &idem_inc,
            &idem_tokens,
            true,
        )
        .await
        .unwrap(),
        "redelivered message must return inserted=false"
    );
    let carol_stat = db_stats::get_user_chat_stats(pool, chat_id, carol)
        .await
        .unwrap()
        .expect("carol has stats");
    assert_eq!(carol_stat.user_messages, 1);
    assert!(
        carol_stat
            .top_words
            .iter()
            .any(|w| w.word == "идемпотентность" && w.cnt == 1)
    );

    // 3. Concurrent word rollups (deadlock stress test with overlapping sorted keys)
    let mut handles = Vec::new();
    for i in 0..8 {
        let p = pool.clone();
        let uid = if i % 2 == 0 { alice } else { bob };
        handles.push(tokio::spawn(async move {
            let text = "компилятор телеграм цитата компилятор postgres";
            let (tokens, wc) = tokenize_words(text, 4);
            let inc = CounterIncrement {
                word_count: wc,
                char_count: 50,
                emoji_count: 2,
                is_command: false,
                media_type: "text".to_owned(),
                is_reply: false,
                is_forward: false,
                ..Default::default()
            };
            let msg = NewMessage {
                chat_id,
                message_id: 200 + i,
                message_thread_id: None,
                user_id: Some(uid),
                sender_chat_id: None,
                sender_name_cache: Some("User"),
                reply_to_message_id: None,
                forward_origin: None,
                text: Some(text),
                entities: None,
                media_type: "text",
                file_id: None,
                file_unique_id: None,
                media_group_id: None,
                special_payload: None,
                is_topic_message: false,
                created_at: now,
            };
            assert!(
                db_stats::ingest_message_and_analytics(&p, &msg, Some(uid), &inc, &tokens, true)
                    .await
                    .expect("concurrent analytics upsert must not deadlock")
            );
        }));
    }
    for h in handles {
        h.await.unwrap();
    }

    let stat = db_stats::get_chat_stats(pool, chat_id).await.unwrap();
    assert_eq!(stat.total_messages, 9);
    let alice_me = db_stats::get_user_chat_stats(pool, chat_id, alice)
        .await
        .unwrap()
        .expect("alice has stats");
    assert_eq!(alice_me.user_messages, 4);
    assert_eq!(alice_me.top_words[0].word, "компилятор");
    assert_eq!(alice_me.top_words[0].cnt, 8);

    // 4. Reputation: +5, progressive cooldown, negative self-cost (-3 costs bob -3!), custom triggers
    let defaults = rep::get_chat_triggers(pool, chat_id).await.unwrap();
    assert_eq!(defaults.pos_words, ["+"]);
    assert_eq!(defaults.neg_words, ["-"]);
    assert_eq!(defaults.pos_emojis, rep::DEFAULT_POS_EMOJIS);
    assert_eq!(defaults.neg_emojis, rep::DEFAULT_NEG_EMOJIS);
    for (input, delta) in [
        ("+", 1),
        ("-", -1),
        ("👍", 1),
        ("👎", -1),
        ("+10", 10),
        ("-10", -10),
        ("1/10", 1),
        ("-1/10", -1),
        ("2/10", 2),
        ("-2/10", -2),
        ("10/10", 10),
        ("-10/10", -10),
    ] {
        assert_eq!(
            match_rep_trigger(input, &defaults, 10).map(|m| m.0),
            Some(delta)
        );
    }
    for input in ["молодец", "кринж", "5", "0/10", "11/10", "3/5"] {
        assert!(match_rep_trigger(input, &defaults, 10).is_none());
    }
    let default_rep_cfg = ReputationConfig::default();
    assert!(!default_rep_cfg.allow_negative_self_balance);
    let res_insufficient = rep::apply_reputation_change(
        pool,
        chat_id,
        alice,
        bob,
        199,
        Some(100),
        5,
        "5/10",
        &default_rep_cfg,
        now,
    )
    .await
    .unwrap();
    assert_eq!(
        res_insufficient,
        RepChangeOutcome::InsufficientSelfBalance {
            giver_balance: 0,
            required: 5,
        }
    );

    let rep_cfg = ReputationConfig {
        allow_negative_self_balance: true,
        ..default_rep_cfg
    };
    let res1 = rep::apply_reputation_change(
        pool,
        chat_id,
        alice,
        bob,
        200,
        Some(100),
        5,
        "5/10",
        &rep_cfg,
        now,
    )
    .await
    .unwrap();
    assert!(matches!(
        res1,
        RepChangeOutcome::Applied {
            giver_balance: -5,
            target_balance: 5,
            delta: 5,
            self_cost: 5,
            cooldown_secs: 75,
        }
    ));

    // Repeat reply on the same rated message returns AlreadyVoted (even before cooldown check)
    let res_dup = rep::apply_reputation_change(
        pool,
        chat_id,
        alice,
        bob,
        2001,
        Some(100),
        1,
        "+",
        &rep_cfg,
        now + Duration::seconds(10),
    )
    .await
    .unwrap();
    assert_eq!(res_dup, RepChangeOutcome::AlreadyVoted);

    // Immediate second vote from Alice on a different message hits progressive cooldown
    let res_cd = rep::apply_reputation_change(
        pool,
        chat_id,
        alice,
        carol,
        201,
        Some(101),
        1,
        "+",
        &rep_cfg,
        now + Duration::seconds(10),
    )
    .await
    .unwrap();
    assert!(matches!(res_cd, RepChangeOutcome::Cooldown { .. }));

    // Ratings never take the recipient below zero. Bob's -3 on Carol (0) is rejected as a
    // whole: Bob is not charged, gets no cooldown and nothing reaches the ledger.
    let balance = |user: i64| {
        sqlx::query_scalar::<_, i64>(
            "SELECT balance FROM rep_balances WHERE chat_id = $1 AND user_id = $2",
        )
        .bind(chat_id)
        .bind(user)
        .fetch_optional(pool)
    };
    let set_balance = |user: i64, value: i64| {
        sqlx::query(
            "INSERT INTO rep_balances (chat_id, user_id, balance) VALUES ($1, $2, $3)
             ON CONFLICT (chat_id, user_id) DO UPDATE SET balance = EXCLUDED.balance",
        )
        .bind(chat_id)
        .bind(user)
        .bind(value)
        .execute(pool)
    };
    let ledger_rows = |message_id: i32| {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM rep_ledger WHERE chat_id = $1 AND message_id = $2",
        )
        .bind(chat_id)
        .bind(message_id)
        .fetch_one(pool)
    };
    let res_floor = rep::apply_reputation_change(
        pool,
        chat_id,
        bob,
        carol,
        202,
        Some(102),
        -3,
        "-3/10",
        &rep_cfg,
        now,
    )
    .await
    .unwrap();
    assert_eq!(
        res_floor,
        RepChangeOutcome::TargetBelowZero { target_balance: 0 }
    );
    assert_eq!(balance(bob).await.unwrap(), Some(5));
    assert_eq!(balance(carol).await.unwrap().unwrap_or(0), 0);
    assert_eq!(ledger_rows(202).await.unwrap(), 0);

    // At 2 points, -2/10 brings Carol exactly to zero. Bob pays 2 (5 -> 3).
    set_balance(carol, 2).await.unwrap();
    let res_zero = rep::apply_reputation_change(
        pool,
        chat_id,
        bob,
        carol,
        203,
        Some(102),
        -2,
        "-2/10",
        &rep_cfg,
        now,
    )
    .await
    .unwrap();
    assert!(matches!(
        res_zero,
        RepChangeOutcome::Applied {
            giver_balance: 3,
            target_balance: 0,
            delta: -2,
            self_cost: 2,
            cooldown_secs: 30,
        }
    ));

    // At 1 point, -2/10 would end at -1: rejected, Carol keeps 1 and no notice is due.
    set_balance(carol, 1).await.unwrap();
    let later = now + Duration::seconds(3600);
    let res_keep = rep::apply_reputation_change(
        pool,
        chat_id,
        alice,
        carol,
        204,
        Some(104),
        -2,
        "-2/10",
        &rep_cfg,
        later,
    )
    .await
    .unwrap();
    assert_eq!(
        res_keep,
        RepChangeOutcome::TargetBelowZero { target_balance: 1 }
    );
    assert_eq!(balance(carol).await.unwrap(), Some(1));
    assert_eq!(ledger_rows(204).await.unwrap(), 0);

    // Two simultaneous -1 votes on 1 point: exactly one applies and Carol stops at zero.
    let (first, second) = tokio::join!(
        rep::apply_reputation_change(
            pool,
            chat_id,
            alice,
            carol,
            205,
            Some(105),
            -1,
            "-",
            &rep_cfg,
            later
        ),
        rep::apply_reputation_change(
            pool,
            chat_id,
            bob,
            carol,
            206,
            Some(105),
            -1,
            "-",
            &rep_cfg,
            later
        ),
    );
    let outcomes = [first.unwrap(), second.unwrap()];
    assert_eq!(
        outcomes
            .iter()
            .filter(|o| matches!(o, RepChangeOutcome::Applied { .. }))
            .count(),
        1,
        "{outcomes:?}"
    );
    assert!(outcomes.contains(&RepChangeOutcome::TargetBelowZero { target_balance: 0 }));
    assert_eq!(balance(carol).await.unwrap(), Some(0));

    let triggers = rep::edit_chat_triggers(
        pool,
        chat_id,
        false,
        1,
        TriggerEditOp::Add,
        &["легенда".to_owned()],
    )
    .await
    .unwrap();
    assert_eq!(triggers.pos_words, ["+", "легенда"]);
    let triggers = rep::edit_chat_triggers(
        pool,
        chat_id,
        true,
        1,
        TriggerEditOp::Add,
        &["🦄".to_owned()],
    )
    .await
    .unwrap();
    assert!(triggers.pos_emojis.contains(&"👍".to_owned()));
    assert!(triggers.pos_emojis.contains(&"🦄".to_owned()));
    assert_eq!(match_rep_trigger("🦄", &triggers, 10).map(|m| m.0), Some(1));

    let custom: bool =
        sqlx::query_scalar("SELECT custom_rep_triggers FROM chats WHERE chat_id = $1")
            .bind(chat_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(custom);
    let other = rep::get_chat_triggers(pool, chat_id - 1).await.unwrap();
    assert!(match_rep_trigger("🦄", &other, 10).is_none());
    assert!(match_rep_trigger("легенда", &other, 10).is_none());

    // 5. Toxic hidden mechanics: assign, guard, backfire, contagion, 1% knockoff
    let toxic_cfg = ToxicConfig::default();
    let t1 = toxic::apply_toxic_nomination(pool, chat_id, alice, bob, 5000, &toxic_cfg, now)
        .await
        .unwrap();
    assert_eq!(t1, ToxicNominationOutcome::Assigned { target_id: bob });

    // Current toxic (Bob) cannot nominate someone else
    let t_guard = toxic::apply_toxic_nomination(pool, chat_id, bob, carol, 5000, &toxic_cfg, now)
        .await
        .unwrap();
    assert_eq!(t_guard, ToxicNominationOutcome::ActorIsAlreadyToxic);

    // Backfire: Carol tries to nominate Alice with roll 200 (< 1500 bps) -> Carol becomes toxic!
    let t_bf = toxic::apply_toxic_nomination(
        pool,
        chat_id,
        carol,
        alice,
        200,
        &toxic_cfg,
        now + Duration::seconds(120),
    )
    .await
    .unwrap();
    assert!(matches!(t_bf, ToxicNominationOutcome::Backfired { .. }));

    // Contagion: Alice replies to current toxic Carol with roll_knockoff=9000, roll_contagion=500 (< 1000) -> Alice catches it!
    let p_cont = toxic::try_passive_toxic_interaction(
        pool,
        chat_id,
        alice,
        carol,
        9000,
        500,
        &toxic_cfg,
        now + Duration::seconds(180),
    )
    .await
    .unwrap();
    assert!(matches!(
        p_cont,
        PassiveToxicOutcome::Contagion {
            prev_toxic_id,
            new_toxic_id,
            ..
        } if prev_toxic_id == carol && new_toxic_id == alice
    ));

    // Crown knockoff: Bob replies to current toxic Alice with roll_knockoff=42 (< 100) -> crown cleared!
    let p_ko = toxic::try_passive_toxic_interaction(
        pool,
        chat_id,
        bob,
        alice,
        42,
        9000,
        &toxic_cfg,
        now + Duration::seconds(240),
    )
    .await
    .unwrap();
    assert!(matches!(
        p_ko,
        PassiveToxicOutcome::KnockedOff { prev_toxic_id, .. } if prev_toxic_id == alice
    ));
    assert_eq!(
        toxic::get_toxic_state(pool, chat_id)
            .await
            .unwrap()
            .and_then(|s| s.current_user_id),
        None
    );

    // 6. Anti-profanity challenge (/nofuck_challenge) + startup cache loader
    let nf_start = nofuck::start_or_status(pool, chat_id, alice, now)
        .await
        .unwrap();
    assert!(matches!(nf_start, ChallengeStartOutcome::Started { .. }));
    let active_pairs = nofuck::load_active_participants(pool).await.unwrap();
    assert!(active_pairs.contains(&(chat_id, alice)));
    let stale = nofuck::record_violation(
        pool,
        chat_id,
        alice,
        now - Duration::seconds(1),
        None,
        now,
        Some("test_rule"),
    )
    .await
    .unwrap();
    assert!(stale.is_none());
    let same_second = DateTime::from_timestamp(now.timestamp(), 0).unwrap();
    let nf_viol = nofuck::record_violation(
        pool,
        chat_id,
        alice,
        same_second,
        None,
        now + Duration::seconds(3600),
        Some("test_rule"),
    )
    .await
    .unwrap()
    .expect("active challenge must record violation");
    assert_eq!(nf_viol.streak_secs, 3600);
    assert!(nf_viol.is_new_record);
    let active_after = nofuck::load_active_participants(pool).await.unwrap();
    assert!(!active_after.contains(&(chat_id, alice)));

    // Hardcore mode: an edit made during the streak counts even for a message sent before it.
    let restart = now + Duration::seconds(7200);
    let older = restart - Duration::seconds(60);
    let edit = restart + Duration::seconds(5);
    nofuck::start_or_status(pool, chat_id, alice, restart)
        .await
        .unwrap();
    let ignored = nofuck::record_violation(pool, chat_id, alice, older, Some(edit), edit, None)
        .await
        .unwrap();
    assert!(
        ignored.is_none(),
        "an old message edit is ignored by default"
    );
    assert!(nofuck::toggle_hardcore(pool, chat_id).await.unwrap());
    let early_edit = nofuck::record_violation(pool, chat_id, alice, older, Some(older), edit, None)
        .await
        .unwrap();
    assert!(
        early_edit.is_none(),
        "an edit before the start never counts"
    );
    let hardcore = nofuck::record_violation(
        pool,
        chat_id,
        alice,
        older,
        Some(edit),
        edit,
        Some("hc_rule"),
    )
    .await
    .unwrap()
    .expect("hardcore mode counts an edit made during the streak");
    assert_eq!(hardcore.streak_secs, 5);
    assert!(!nofuck::toggle_hardcore(pool, chat_id).await.unwrap());

    // 7. GIF & Sticker pool + per-chat isolation on identical file_unique_id + voting
    media_pool::index_media(
        pool,
        "gif",
        "uniq_gif_test_1",
        "fid_gif_1",
        chat_id,
        Some(alice),
    )
    .await
    .unwrap();
    let unrev = media_pool::fetch_gifs(pool, Some(chat_id), false, 5)
        .await
        .unwrap();
    assert!(unrev.iter().any(|g| g.file_unique_id == "uniq_gif_test_1"));
    // Cross-chat isolation: another chat must not see this chat's media when scoped
    let other_chat = media_pool::fetch_gifs(pool, Some(chat_id - 1), false, 5)
        .await
        .unwrap();
    assert!(
        !other_chat
            .iter()
            .any(|g| g.file_unique_id == "uniq_gif_test_1")
    );
    // Indexing the exact same file_unique_id in another chat must create an independent row
    media_pool::index_media(
        pool,
        "gif",
        "uniq_gif_test_1",
        "fid_gif_chat2",
        chat_id - 1,
        Some(bob),
    )
    .await
    .unwrap();
    let other_chat_after = media_pool::fetch_gifs(pool, Some(chat_id - 1), false, 5)
        .await
        .unwrap();
    assert!(
        other_chat_after
            .iter()
            .any(|g| g.file_unique_id == "uniq_gif_test_1" && g.file_id == "fid_gif_chat2")
    );

    let gif_id = unrev
        .iter()
        .find(|g| g.file_unique_id == "uniq_gif_test_1")
        .unwrap()
        .id;
    media_pool::record_bot_sent_media(pool, chat_id, 555, gif_id)
        .await
        .unwrap();
    let vote = media_pool::vote_on_sent_media(pool, chat_id, 555, bob, 1, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(vote.new_status, "approved");

    // Chat 2's copy of the same file_unique_id remains unreviewed despite Chat 1 approving it
    let other_chat_still_unrev = media_pool::fetch_gifs(pool, Some(chat_id - 1), false, 5)
        .await
        .unwrap();
    assert!(
        other_chat_still_unrev
            .iter()
            .any(|g| g.file_unique_id == "uniq_gif_test_1")
    );

    verify_media_vote_totals(pool, chat_id, gif_id, alice, bob).await;
    verify_media_threshold_change(pool).await;
    // Prune helper smoke check
    let _ = media_pool::prune_old_sent_media(pool, 14).await.unwrap();

    // 8. Quote settings persistence (including glass, backdrop, partial quote mode, topic badge)
    let mut qs = QuoteSettings::default_for(chat_id, 2.0);
    assert!(qs.include_reply && qs.include_media);
    qs.output_format = "img".to_owned();
    qs.smart_crop = true;
    qs.bubble_style = "classic".to_owned();
    qs.backdrop_style = "doodle".to_owned();
    qs.partial_quote_mode = "plain".to_owned();
    qs.show_topic_badge = false;
    quotes::upsert_settings(pool, &qs).await.unwrap();
    let loaded_qs = quotes::get_or_default_settings(pool, chat_id, 2.0)
        .await
        .unwrap();
    assert!(loaded_qs.include_reply && loaded_qs.include_media);
    assert_eq!(loaded_qs.output_format, "img");
    assert!(loaded_qs.smart_crop);
    assert_eq!(loaded_qs.bubble_style, "classic");
    assert_eq!(loaded_qs.backdrop_style, "doodle");
    assert_eq!(loaded_qs.partial_quote_mode, "plain");
    assert!(!loaded_qs.show_topic_badge);

    // 8b. Forum topics + media album grouping + usage-based sticker top + pack linking
    archive::upsert_forum_topic(pool, chat_id, topic_id, "Обсуждение Rust")
        .await
        .unwrap();
    archive::upsert_forum_topic(pool, chat_id, topic_id, "Rust и Postgres")
        .await
        .unwrap();
    let topics_map = archive::get_forum_topics_map(pool, chat_id, &[topic_id])
        .await
        .unwrap();
    assert_eq!(
        topics_map.get(&topic_id).map(String::as_str),
        Some("Rust и Postgres")
    );

    for i in 0..5i32 {
        let is_photo = i < 3;
        archive::insert_message(
            pool,
            &NewMessage {
                chat_id,
                message_id: 900 + i,
                message_thread_id: Some(topic_id),
                user_id: Some(alice),
                sender_chat_id: None,
                sender_name_cache: None,
                reply_to_message_id: None,
                forward_origin: None,
                text: if i == 0 {
                    Some("Альбом с митапа")
                } else {
                    (!is_photo).then_some("Текст после альбома")
                },
                entities: None,
                media_type: if is_photo { "photo" } else { "text" },
                file_id: is_photo.then_some("album_fid"),
                file_unique_id: is_photo.then_some("album_uniq"),
                media_group_id: Some(if is_photo { "mg_test_001" } else { "" }),
                special_payload: None,
                is_topic_message: true,
                created_at: now,
            },
        )
        .await
        .unwrap();
    }
    let album_rows = archive::get_album_messages(pool, chat_id, "mg_test_001", 10)
        .await
        .unwrap();
    assert_eq!(album_rows.len(), 3);
    assert_eq!(album_rows[0].message_id, 900);
    assert_eq!(album_rows[0].text.as_deref(), Some("Альбом с митапа"));

    let forward = archive::get_messages_forward(pool, chat_id, 900, true, Some(topic_id), 3)
        .await
        .unwrap();
    let backward = archive::get_messages_backward(pool, chat_id, 904, true, Some(topic_id), 3)
        .await
        .unwrap();
    for rows in [forward, backward] {
        assert_eq!(
            rows.iter().map(|m| m.message_id).collect::<Vec<_>>(),
            [900, 901, 902, 903, 904]
        );
    }

    // Link existing bot-created pack to chat_id, then verify cross-chat theft protection
    let linked = quotes::link_existing_pack(
        pool,
        chat_id,
        alice,
        "linked_group_pack_by_testbot",
        "Привязанный пак",
        17,
    )
    .await
    .unwrap();
    let linked_row = match linked {
        LinkPackOutcome::Linked(row) => row,
        other => panic!("expected Linked, got {other:?}"),
    };
    assert_eq!(linked_row.sticker_count, 17);
    assert!(linked_row.is_active);

    // Self-heal owner update
    quotes::update_pack_owner(pool, linked_row.id, bob)
        .await
        .unwrap();
    assert_eq!(
        quotes::get_active_pack(pool, chat_id)
            .await
            .unwrap()
            .unwrap()
            .owner_user_id,
        bob
    );

    // Attempting to link the same active pack from another chat must be rejected
    let stolen = quotes::link_existing_pack(
        pool,
        chat_id - 1,
        bob,
        "linked_group_pack_by_testbot",
        "Украденный пак",
        17,
    )
    .await
    .unwrap();
    assert!(matches!(stolen, LinkPackOutcome::BoundToAnotherChat));

    // Re-linking to the same chat reactivates it cleanly
    let reactivated = quotes::link_existing_pack(
        pool,
        chat_id,
        bob,
        "linked_group_pack_by_testbot",
        "Обновленный пак",
        18,
    )
    .await
    .unwrap();
    assert!(matches!(reactivated, LinkPackOutcome::Reactivated(_)));

    // Usage-based sticker top (/qtop): all-time, 7d windowed, chat-pack-only, and top packs
    for idx in 0..3 {
        quotes::record_sticker_usage(
            pool,
            chat_id,
            "u_st_chat_pack",
            "fid_st_chat_pack",
            Some("linked_group_pack_by_testbot"),
            Some("😂"),
            false,
            false,
        )
        .await
        .unwrap();
        archive::insert_message(
            pool,
            &NewMessage {
                chat_id,
                message_id: 950 + idx,
                message_thread_id: None,
                user_id: Some(alice),
                sender_chat_id: None,
                sender_name_cache: None,
                reply_to_message_id: None,
                forward_origin: None,
                text: None,
                entities: None,
                media_type: "sticker",
                file_id: Some("fid_st_chat_pack"),
                file_unique_id: Some("u_st_chat_pack"),
                media_group_id: None,
                special_payload: None,
                is_topic_message: false,
                created_at: now - Duration::hours(2),
            },
        )
        .await
        .unwrap();
    }
    for _ in 0..5 {
        quotes::record_sticker_usage(
            pool,
            chat_id,
            "u_st_ext_top",
            "fid_st_ext_top",
            Some("external_memes_pack"),
            Some("🔥"),
            false,
            false,
        )
        .await
        .unwrap();
    }

    let top_all = quotes::get_top_used_stickers(pool, chat_id, None, false, 10)
        .await
        .unwrap();
    assert_eq!(top_all.len(), 2);
    assert_eq!(top_all[0].file_unique_id, "u_st_ext_top");
    assert_eq!(top_all[0].use_count, 5);
    assert_eq!(top_all[1].file_unique_id, "u_st_chat_pack");
    assert_eq!(top_all[1].use_count, 3);

    let top_pack_only = quotes::get_top_used_stickers(pool, chat_id, None, true, 10)
        .await
        .unwrap();
    assert_eq!(top_pack_only.len(), 1);
    assert_eq!(top_pack_only[0].file_unique_id, "u_st_chat_pack");

    let top_7d =
        quotes::get_top_used_stickers(pool, chat_id, Some(now - Duration::days(7)), false, 10)
            .await
            .unwrap();
    assert_eq!(top_7d.len(), 1);
    assert_eq!(top_7d[0].file_unique_id, "u_st_chat_pack");
    assert_eq!(top_7d[0].use_count, 3);

    let top_packs = quotes::get_top_used_packs(pool, chat_id, 10).await.unwrap();
    assert_eq!(top_packs.len(), 2);
    assert_eq!(top_packs[0].set_name, "external_memes_pack");
    assert_eq!(top_packs[0].total_uses, 5);

    // Ensure empty BTreeMap analytics call is safe too
    let empty_tokens: BTreeMap<String, i64> = BTreeMap::new();
    let photo_msg = NewMessage {
        chat_id,
        message_id: 299,
        message_thread_id: None,
        user_id: Some(carol),
        sender_chat_id: None,
        sender_name_cache: Some("Carol"),
        reply_to_message_id: None,
        forward_origin: None,
        text: None,
        entities: None,
        media_type: "photo",
        file_id: None,
        file_unique_id: None,
        media_group_id: None,
        special_payload: None,
        is_topic_message: false,
        created_at: now,
    };
    db_stats::ingest_message_and_analytics(
        pool,
        &photo_msg,
        Some(carol),
        &CounterIncrement {
            media_type: "photo".to_owned(),
            ..Default::default()
        },
        &empty_tokens,
        true,
    )
    .await
    .unwrap();

    // 9. QuotLy 1:1 multi-pack management + group rename + group->supergroup migration
    let old_group_id = -444000111i64;
    let new_supergroup_id = -100444000222i64;
    for cid in [old_group_id, new_supergroup_id] {
        sqlx::query("DELETE FROM chat_migrations WHERE old_chat_id = $1 OR new_chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM chats WHERE chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM sticker_packs WHERE chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM forum_topics WHERE chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM sticker_usage WHERE chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM quote_settings WHERE scope_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM user_chat_counters WHERE chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM rep_balances WHERE chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM rep_cooldowns WHERE chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM rep_reaction_votes WHERE chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM nofuck_challenges WHERE chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM media_pool WHERE source_chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM messages WHERE chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
    }

    archive::upsert_chat(
        pool,
        old_group_id,
        "group",
        Some("Old Group Name"),
        None,
        false,
        false,
    )
    .await
    .unwrap();
    archive::update_member_admin_info(pool, old_group_id, alice, true, Some("главный"))
        .await
        .unwrap();
    rep::toggle_rating_switch(pool, old_group_id).await.unwrap(); // rating_enabled -> false
    verify_pair_cooldowns(pool, old_group_id, alice, bob, carol, now).await;

    let idx1 = quotes::next_pack_index(pool, old_group_id).await.unwrap();
    assert_eq!(idx1, 1);
    let p1 = quotes::create_pack_record(
        pool,
        old_group_id,
        idx1,
        alice,
        "g444000111_p1_by_testbot",
        "Old Group Name — цитаты #1 (@testbot)",
        1,
    )
    .await
    .unwrap();
    quotes::record_pack_item(
        pool,
        p1.id,
        "st_fid_1",
        "st_uniq_1",
        old_group_id,
        Some(10),
        alice,
        None,
        Some(120),
    )
    .await
    .unwrap();
    // Rename pack #1
    quotes::rename_pack(pool, p1.id, "Золотой фонд чата")
        .await
        .unwrap();
    // Create pack #2 explicitly
    let idx2 = quotes::next_pack_index(pool, old_group_id).await.unwrap();
    assert_eq!(idx2, 2);
    let p2 = quotes::create_pack_record(
        pool,
        old_group_id,
        idx2,
        bob,
        "g444000111_p2_by_testbot",
        "Том 2",
        1,
    )
    .await
    .unwrap();
    assert_eq!(
        quotes::get_active_pack(pool, old_group_id)
            .await
            .unwrap()
            .unwrap()
            .id,
        p2.id
    );
    // Switch active pack back to #1 after cleanup
    quotes::remove_pack_item(pool, p1.id, "st_uniq_1", Some(119))
        .await
        .unwrap();
    assert!(
        quotes::set_active_pack(pool, old_group_id, p1.id)
            .await
            .unwrap()
    );
    assert_eq!(
        quotes::get_active_pack(pool, old_group_id)
            .await
            .unwrap()
            .unwrap()
            .sticker_count,
        119
    );

    // Group rename must NOT lose sticker pack binding
    archive::upsert_chat(
        pool,
        old_group_id,
        "group",
        Some("Completely Renamed Group"),
        None,
        false,
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        quotes::list_chat_packs(pool, old_group_id)
            .await
            .unwrap()
            .len(),
        2
    );

    // Seed an early message + colliding media row in new_supergroup_id before migration runs
    archive::upsert_chat(
        pool,
        new_supergroup_id,
        "supergroup",
        Some("Completely Renamed Group"),
        None,
        false,
        false,
    )
    .await
    .unwrap();
    media_pool::index_media(
        pool,
        "gif",
        "mig_gif_dup",
        "fid_old",
        old_group_id,
        Some(alice),
    )
    .await
    .unwrap();
    media_pool::index_media(
        pool,
        "gif",
        "mig_gif_dup",
        "fid_new",
        new_supergroup_id,
        Some(bob),
    )
    .await
    .unwrap();
    sqlx::query("INSERT INTO media_votes (media_id, user_id, vote)
        SELECT id, $2, -1 FROM media_pool WHERE source_chat_id = $1 AND file_unique_id = 'mig_gif_dup'")
        .bind(old_group_id).bind(alice).execute(pool).await.unwrap();
    let _ = nofuck::start_or_status(pool, old_group_id, alice, now)
        .await
        .unwrap();
    archive::upsert_forum_topic(pool, old_group_id, 77, "Важное")
        .await
        .unwrap();
    quotes::record_sticker_usage(
        pool,
        old_group_id,
        "mig_st_1",
        "mig_fid_1",
        Some("g444000111_p1_by_testbot"),
        Some("💜"),
        false,
        false,
    )
    .await
    .unwrap();
    quotes::record_sticker_usage(
        pool,
        new_supergroup_id,
        "mig_st_1",
        "mig_fid_1_new",
        Some("g444000111_p1_by_testbot"),
        Some("💜"),
        false,
        false,
    )
    .await
    .unwrap();

    let (bot, state) = test_bot_state(&db);
    let membership = verify_membership_updates(&bot, &state, old_group_id, alice).await;

    use slovobot_pro::bot::releases::toggle_subscription;
    use teloxide::types::{ChatId, MessageId};
    for (chat, id, enabled) in [
        (old_group_id, 1, true),
        (new_supergroup_id, 1, true),
        (new_supergroup_id, 2, false),
    ] {
        assert_eq!(
            toggle_subscription(pool, ChatId(chat), MessageId(id))
                .await
                .unwrap(),
            Some(enabled)
        );
    }

    // Perform atomic group -> supergroup migration
    assert!(
        archive::migrate_chat_id(pool, old_group_id, new_supergroup_id, 3)
            .await
            .unwrap()
    );
    // Second call (e.g. migrate_from_chat_id after migrate_to_chat_id) must be an idempotent no-op
    assert!(
        !archive::migrate_chat_id(pool, old_group_id, new_supergroup_id, 3)
            .await
            .unwrap()
    );

    let merged: (i32, String) = sqlx::query_as("SELECT score, status FROM media_pool WHERE source_chat_id = $1 AND file_unique_id = 'mig_gif_dup'")
        .bind(new_supergroup_id).fetch_one(pool).await.unwrap();
    assert_eq!(merged, (-1, "banned".into()));
    // Both sticker packs + custom title + active flag survive under new_supergroup_id!
    let migrated_packs = quotes::list_chat_packs(pool, new_supergroup_id)
        .await
        .unwrap();
    assert_eq!(migrated_packs.len(), 2);
    assert_eq!(migrated_packs[0].pack_title, "Золотой фонд чата");
    assert!(migrated_packs[0].is_active);
    assert_eq!(migrated_packs[1].pack_title, "Том 2");
    assert!(
        quotes::list_chat_packs(pool, old_group_id)
            .await
            .unwrap()
            .is_empty()
    );
    let release_notifications: bool =
        sqlx::query_scalar("SELECT release_notifications FROM chats WHERE chat_id = $1")
            .bind(new_supergroup_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(
        !release_notifications,
        "migration must preserve an explicit opt-out"
    );

    // Chat settings & chat_members FK survived migration
    let targets: Vec<i64> = sqlx::query_scalar(
        "SELECT target_id FROM rep_cooldowns WHERE chat_id = $1 AND giver_id = $2 ORDER BY target_id"
    ).bind(new_supergroup_id).bind(alice).fetch_all(pool).await.unwrap();
    assert_eq!(targets, [bob, carol]);
    assert!(
        !rep::is_rating_enabled(pool, new_supergroup_id)
            .await
            .unwrap()
    );
    assert_eq!(stored_membership(pool, new_supergroup_id).await, membership);
    let migrated_member = archive::get_chat_member(pool, new_supergroup_id, alice)
        .await
        .unwrap()
        .expect("chat_members must survive migration");
    assert_eq!(migrated_member.tg_admin_title.as_deref(), Some("главный"));
    assert!(
        nofuck::load_active_participants(pool)
            .await
            .unwrap()
            .contains(&(new_supergroup_id, alice))
    );
    // Forum topics & merged sticker usage survived migration
    let migrated_topics = archive::get_forum_topics_map(pool, new_supergroup_id, &[77])
        .await
        .unwrap();
    assert_eq!(migrated_topics.get(&77).map(String::as_str), Some("Важное"));
    let migrated_top = quotes::get_top_used_stickers(pool, new_supergroup_id, None, false, 10)
        .await
        .unwrap();
    assert_eq!(migrated_top.len(), 1);
    assert_eq!(migrated_top[0].use_count, 2);

    let late_removal = membership_update(
        old_group_id,
        alice,
        state.bot_user_id,
        json!({"status": "member"}),
        json!({"status": "left"}),
    );
    handle_my_chat_member(bot.clone(), late_removal, state.clone())
        .await
        .unwrap();
    let old_chat_exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM chats WHERE chat_id = $1)")
            .bind(old_group_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(!old_chat_exists);
    assert_eq!(stored_membership(pool, new_supergroup_id).await, membership);
    verify_message_edits(&bot, &state, chat_id, bob).await;
    verify_active_traffic_heals_membership(&bot, &state, chat_id, alice).await;
    verify_word_stats_backfill(pool, chat_id, alice).await;
    verify_v1_3_0_rollback_parity_pardon_and_privacy(pool).await;
}

fn test_bot_state(db: &Database) -> (AppBot, AppState) {
    let cfg = Arc::new(AppConfig::default());
    let command_cooldowns = slovobot_pro::bot::cooldowns::CommandCooldowns::new(&cfg.cooldowns);
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let raw_bot = Bot::with_client("test-token", http.clone())
        .set_api_url("http://localhost:0".parse().unwrap());
    let metrics = Arc::new(slovobot_pro::observability::Metrics::default());
    let tg_raw = tg_raw::TgRaw::new(
        http.clone(),
        raw_bot.api_url().as_str(),
        "test-token",
        slovobot_pro::bot::metrics_raw_observer(Arc::clone(&metrics)),
    );
    let button_policy = Arc::new(slovobot_pro::bot::button_policy::SlovobotButtonPolicy::new(
        cfg.telegram.buttons.clone(),
    ));
    let bot = tg_raw::StyledBot::new(raw_bot, tg_raw, button_policy).throttle(Default::default());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let outbound =
        slovobot_pro::bot::outbound::OutboundSender::new(Arc::clone(&metrics), shutdown.clone());
    let state = AppState {
        assets: AssetCache::new(
            cfg.storage.cache_dir.clone(),
            cfg.storage.twemoji_base_url.clone(),
            http.clone(),
        ),
        cfg,
        db: db.clone(),
        llm_http: http.clone(),
        http,
        renderer: QuoteRenderer::new(1),
        metrics,
        outbound,
        bot_username: Arc::new("testbot".to_owned()),
        bot_user_id: 1,
        anekdot_base_url: slovobot_pro::features::jokes::ANEKDOT_BASE_URL.into(),
        anek_searches: slovobot_pro::features::jokes::anek_search_cache(),
        llm_cooldowns: Cache::new(10),
        ai_cost: Arc::new(slovobot_pro::db::llm_cost::LlmCostTracker::in_memory(0.0)),
        command_cooldowns,
        dm_forward_batches: Default::default(),
        command_tasks: Default::default(),
        tasks: Default::default(),
        shutdown,
        active_nofuck: Default::default(),
        daily_rolls_in_progress: Default::default(),
        daily_suspense_delay: std::time::Duration::ZERO,
        help_debounce: Cache::new(10),
        active_help_hubs: Default::default(),
        pending_audits: Arc::new(slovobot_pro::bot::dm_settings::PendingAuditState::new()),
        auto_cleanup_secs: Cache::new(10),
        chat_modules: Cache::new(10),
        delete_trigger_commands: Cache::new(10),
        synced_chat_commands: Cache::new(10),
        syncing_chat_commands: Default::default(),
        admin_status_cache: Cache::builder()
            .max_capacity(10)
            .support_invalidation_closures()
            .build(),
        daystats_debounce: Cache::new(10),
        pending_bot_memberships: Default::default(),
        known_chats: Cache::new(10),
        known_users: Cache::new(10),
        rep_triggers: Cache::new(10),
        custom_emoji_aliases: Cache::new(10),
        chat_cooldowns: Cache::new(10),
        rating_enabled: Cache::new(10),
        gif_enabled: Cache::new(10),
        archive_texts: Cache::new(10),
        gif_cleanup: Default::default(),
        toxic_holders: Cache::new(10),
        chat_ranks: Cache::new(10),
        chat_ranks_table: Cache::new(4),
        pack_locks: Default::default(),
        pending_pack_creations: Cache::new(10),
        pending_pack_imports: Cache::new(10),
        share_snapshots: Cache::new(10),
        command_authors: Cache::new(10),
        bot_message_owners: Cache::new(10),
        bot_message_triggers: Cache::new(10),
        bot_reply_groups: Cache::new(10),
        last_user_bot_msg: Cache::new(10),
        aggregated_slots: Default::default(),
        achievement_dirty: Default::default(),
        achievement_sync_debounce: Cache::new(100),
        inline_state: Arc::new(slovobot_pro::bot::inline::InlineRuntimeState::new(
            "test-token",
        )),
        openai_oauth: None,
    };
    (bot, state)
}

async fn verify_pair_cooldowns(
    pool: &PgPool,
    chat: i64,
    giver: i64,
    first: i64,
    second: i64,
    now: DateTime<Utc>,
) {
    let global = ReputationConfig::default();
    let pairs = ReputationConfig {
        cooldown_per_target: true,
        ..global.clone()
    };
    let vote = |id, target, cfg, time| {
        rep::apply_reaction_reputation_change(pool, chat, giver, target, id, 1, "👍", cfg, time)
    };
    assert!(matches!(
        vote(1, first, &global, now).await.unwrap(),
        Some(RepChangeOutcome::Applied { .. })
    ));
    assert!(matches!(
        vote(2, second, &pairs, now).await.unwrap(),
        Some(RepChangeOutcome::Cooldown { .. })
    ));
    let later = now + Duration::seconds(global.cooldown_for_delta(1) + 1);
    let (a, b) = tokio::join!(vote(3, first, &pairs, later), vote(4, first, &pairs, later));
    let results = [a.unwrap(), b.unwrap()];
    assert!(
        results
            .iter()
            .any(|r| matches!(r, Some(RepChangeOutcome::Applied { .. })))
    );
    assert!(
        results
            .iter()
            .any(|r| matches!(r, Some(RepChangeOutcome::Cooldown { .. })))
    );
    assert!(matches!(
        vote(5, second, &global, later).await.unwrap(),
        Some(RepChangeOutcome::Cooldown { .. })
    ));
    // A failed reaction did not consume the vote and the first recipient stays on cooldown.
    assert!(matches!(
        vote(2, second, &pairs, later).await.unwrap(),
        Some(RepChangeOutcome::Applied { .. })
    ));
    assert!(matches!(
        vote(6, first, &pairs, later).await.unwrap(),
        Some(RepChangeOutcome::Cooldown { .. })
    ));
}

async fn stored_membership(pool: &PgPool, chat_id: i64) -> (String, bool, DateTime<Utc>) {
    sqlx::query_as(
        "SELECT bot_status, bot_is_admin, bot_status_updated_at FROM chats WHERE chat_id = $1",
    )
    .bind(chat_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

fn membership_update(
    chat_id: i64,
    actor_id: i64,
    bot_id: i64,
    mut old: Value,
    mut new: Value,
) -> ChatMemberUpdated {
    let bot_user = json!({"id": bot_id, "is_bot": true, "first_name": "Test"});
    old["user"] = bot_user.clone();
    new["user"] = bot_user;
    serde_json::from_value(json!({
        "chat": {"id": chat_id, "type": "group", "title": "Old Group Name"},
        "from": {"id": actor_id, "is_bot": false, "first_name": "Tester"},
        "date": Utc::now().timestamp(),
        "old_chat_member": old,
        "new_chat_member": new
    }))
    .unwrap()
}

async fn verify_membership_updates(
    bot: &AppBot,
    state: &AppState,
    chat_id: i64,
    user_id: i64,
) -> (String, bool, DateTime<Utc>) {
    let pool = state.db.pool();
    let member = json!({"status": "member"});
    let admin = json!({
        "status": "administrator", "is_anonymous": false, "can_be_edited": true,
        "can_manage_chat": true, "can_change_info": true, "can_delete_messages": true,
        "can_manage_video_chats": false, "can_invite_users": true,
        "can_restrict_members": true, "can_promote_members": false
    });
    let restricted = json!({
        "status": "restricted", "until_date": 0, "is_member": true,
        "can_send_messages": true, "can_send_audios": false,
        "can_send_documents": false, "can_send_photos": false,
        "can_send_videos": false, "can_send_video_notes": false,
        "can_send_voice_notes": false, "can_send_other_messages": false,
        "can_add_web_page_previews": false, "can_change_info": false,
        "can_invite_users": false, "can_pin_messages": false,
        "can_manage_topics": false, "can_send_polls": false
    });
    let mut restricted_non_member = restricted.clone();
    restricted_non_member["is_member"] = json!(false);
    let kicked = json!({"status": "kicked", "until_date": 0});
    let mut previous = json!({"status": "left"});
    sqlx::query(
        "UPDATE chats SET gif_enabled = FALSE, custom_rep_triggers = TRUE WHERE chat_id = $1",
    )
    .bind(chat_id)
    .execute(pool)
    .await
    .unwrap();

    let retry_pool = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(std::time::Duration::from_secs(1))
        .connect_with(pool.connect_options().as_ref().clone())
        .await
        .unwrap();
    let mut retry_state = state.clone();
    retry_state.db = Database::from_pool(retry_pool);

    for (next, status, is_admin) in [
        (member.clone(), "member", false),
        (admin.clone(), "administrator", true),
        (member.clone(), "member", false),
        (restricted, "restricted", false),
        (restricted_non_member.clone(), "left", false),
        (member.clone(), "member", false),
        (kicked, "kicked", false),
        (restricted_non_member, "left", false),
        (admin, "administrator", true),
    ] {
        state.known_chats.insert(
            chat_id,
            ChatMeta {
                chat_type: "group",
                title: None,
                username: None,
                is_forum: false,
            },
        );
        let inactive = matches!(status, "left" | "kicked");
        if inactive {
            state.rep_triggers.insert(
                chat_id,
                Arc::new(rep::get_chat_triggers(pool, chat_id).await.unwrap()),
            );
            state.rating_enabled.insert(chat_id, false);
            state.gif_enabled.insert(chat_id, false);
            state.toxic_holders.insert(chat_id, Some(user_id));
            state.chat_ranks.insert(chat_id, 1);
        }
        let update = membership_update(
            chat_id,
            user_id,
            state.bot_user_id,
            previous.clone(),
            next.clone(),
        );
        if status == "kicked" {
            let held_connection = retry_state.db.pool().acquire().await.unwrap();
            let release_connection = async {
                tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                assert_eq!(stored_membership(pool, chat_id).await.0, "member");
                assert!(!state.active_nofuck.contains(&(chat_id, user_id)));
                drop(held_connection);
            };
            let (response, ()) = tokio::join!(
                handle_my_chat_member(bot.clone(), update, retry_state.clone()),
                release_connection,
            );
            response.unwrap();
        } else if is_admin && previous["is_member"] == false {
            let held_connection = retry_state.db.pool().acquire().await.unwrap();
            handle_my_chat_member(bot.clone(), update, retry_state.clone())
                .await
                .unwrap();
            assert_eq!(stored_membership(pool, chat_id).await.0, "left");
            assert!(state.pending_bot_memberships.contains_key(&chat_id));
            assert!(!state.active_nofuck.contains(&(chat_id, user_id)));
            drop(held_connection);

            let retry_message = serde_json::from_value(json!({
                "chat": {"id": chat_id, "type": "group", "title": "Old Group Name"},
                "from": {"id": user_id, "is_bot": false, "first_name": "Tester"},
                "message_id": 9022,
                "date": Utc::now().timestamp(),
                "edit_date": Utc::now().timestamp(),
                "text": "Сообщение после возвращения бота"
            }))
            .unwrap();
            handle_edited_message(bot.clone(), retry_message, retry_state.clone())
                .await
                .unwrap();
            assert!(!state.pending_bot_memberships.contains_key(&chat_id));
            assert_eq!(
                state.known_chats.get(&chat_id).unwrap().title.as_deref(),
                Some("Old Group Name")
            );
        } else {
            handle_my_chat_member(bot.clone(), update, state.clone())
                .await
                .unwrap();
            assert!(state.known_chats.get(&chat_id).is_none());
        }
        let stored = stored_membership(pool, chat_id).await;
        assert_eq!((stored.0.as_str(), stored.1), (status, is_admin));
        assert_eq!(state.active_nofuck.contains(&(chat_id, user_id)), !inactive);
        if inactive {
            assert!(state.known_chats.get(&chat_id).is_none());
            assert!(state.rep_triggers.get(&chat_id).is_none());
            assert!(state.rating_enabled.get(&chat_id).is_none());
            assert!(state.gif_enabled.get(&chat_id).is_none());
            assert!(state.toxic_holders.get(&chat_id).is_none());
            assert!(state.chat_ranks.get(&chat_id).is_none());
            assert!(
                !nofuck::load_active_participants(pool)
                    .await
                    .unwrap()
                    .contains(&(chat_id, user_id))
            );
        }
        previous = next;
    }

    let membership = stored_membership(pool, chat_id).await;
    let mut unrelated = membership_update(
        chat_id,
        user_id,
        state.bot_user_id,
        previous,
        json!({"status": "left"}),
    );
    unrelated.new_chat_member.user.id = UserId(state.bot_user_id as u64 + 1);
    state.rating_enabled.insert(chat_id, false);
    handle_my_chat_member(bot.clone(), unrelated, state.clone())
        .await
        .unwrap();
    assert_eq!(stored_membership(pool, chat_id).await, membership);
    assert_eq!(state.rating_enabled.get(&chat_id), Some(false));
    assert!(state.active_nofuck.contains(&(chat_id, user_id)));
    assert!(!state.pending_bot_memberships.contains_key(&chat_id));

    let flags: (bool, bool, bool) = sqlx::query_as(
        "SELECT rating_enabled, gif_enabled, custom_rep_triggers FROM chats WHERE chat_id = $1",
    )
    .bind(chat_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(flags, (false, false, true));
    assert_eq!(
        nofuck::load_active_participants_for_chat(pool, chat_id)
            .await
            .unwrap(),
        vec![(chat_id, user_id)]
    );
    membership
}

async fn verify_media_vote_totals(pool: &PgPool, chat: i64, gif: i64, alice: i64, bob: i64) {
    let sticker: i64 = sqlx::query_scalar(
        "INSERT INTO media_pool (pool_kind, file_unique_id, file_id, source_chat_id)
         VALUES ('sticker', 'vote_test_sticker', 'fid', $1) RETURNING id",
    )
    .bind(chat)
    .fetch_one(pool)
    .await
    .unwrap();
    for id in [gif, sticker] {
        for msg in [556, 557] {
            media_pool::record_bot_sent_media(pool, chat, msg, id)
                .await
                .unwrap();
        }
        let cast = |message, user, vote| {
            media_pool::vote_on_sent_media(pool, chat, message, user, vote, 3)
        };
        let (a, b) = tokio::join!(cast(556, alice, -1), cast(557, bob, -1));
        let scores = [a.unwrap().unwrap().score, b.unwrap().unwrap().score];
        assert!(scores.contains(&-2));
        let result = cast(556, 1234567, 1).await.unwrap().unwrap();
        assert_eq!(result.score, -1);
        assert_eq!(result.new_status, "banned");
        for mode in [true, false] {
            let items = if id == gif {
                media_pool::fetch_gifs(pool, Some(chat), mode, 5)
                    .await
                    .unwrap()
            } else {
                media_pool::fetch_stickers(pool, Some(chat), mode, 5)
                    .await
                    .unwrap()
            };
            assert!(!items.iter().any(|item| item.id == id));
        }
        let neutral = cast(557, 1234568, 1).await.unwrap().unwrap();
        assert_eq!(neutral.score, 0);
        assert_eq!(neutral.new_status, "unreviewed");
        let changed = cast(556, alice, 1).await.unwrap().unwrap();
        assert_eq!(changed.score, 2);
        if id == gif {
            assert_eq!(changed.new_status, "unreviewed");
            assert!(
                media_pool::fetch_gifs(pool, Some(chat), false, 5)
                    .await
                    .unwrap()
                    .iter()
                    .any(|item| item.id == gif)
            );
            let approved = cast(557, 1234569, 1).await.unwrap().unwrap();
            assert_eq!(approved.score, 3);
            assert_eq!(approved.new_status, "approved");
            assert!(
                media_pool::fetch_gifs(pool, Some(chat), true, 5)
                    .await
                    .unwrap()
                    .iter()
                    .any(|item| item.id == gif)
            );
        } else {
            assert_eq!(changed.new_status, "approved");
        }
    }
}

async fn verify_media_threshold_change(pool: &PgPool) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("CREATE TEMP TABLE media_pool (LIKE public.media_pool INCLUDING DEFAULTS INCLUDING IDENTITY) ON COMMIT DROP")
        .execute(&mut *tx).await.unwrap();
    sqlx::query(
        "INSERT INTO media_pool (pool_kind, file_unique_id, file_id, score, status)
        SELECT 'gif', n::text, n::text, 2, 'approved' FROM generate_series(1, 1001) n",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("INSERT INTO media_pool (pool_kind, file_unique_id, file_id, score, status)
        VALUES ('gif', 'legacy', 'legacy', -1, 'unreviewed'), ('sticker', 'st', 'st', 1, 'approved')")
        .execute(&mut *tx).await.unwrap();
    for (threshold, expected) in [(3, (1001, 1, 1)), (1, (0, 1002, 1))] {
        media_pool::reconcile_statuses(&mut tx, threshold)
            .await
            .unwrap();
        let counts: (i64, i64, i64) = sqlx::query_as("SELECT COUNT(*) FILTER (WHERE status = 'unreviewed'),
            COUNT(*) FILTER (WHERE status = 'approved'), COUNT(*) FILTER (WHERE status = 'banned') FROM media_pool")
            .fetch_one(&mut *tx).await.unwrap();
        assert_eq!(counts, expected);
    }
    tx.rollback().await.unwrap();
}

async fn verify_message_edits(bot: &AppBot, state: &AppState, chat_id: i64, user_id: i64) {
    let pool = state.db.pool();
    let analytics_before = edit_analytics_snapshot(pool, chat_id, user_id).await;
    let archived_before = state
        .metrics
        .messages_archived_total
        .load(Ordering::Relaxed);
    let edited_at = DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap();
    let created_at = edited_at - Duration::minutes(1);
    let original = NewMessage {
        chat_id,
        message_id: 9020,
        message_thread_id: Some(77),
        user_id: Some(user_id),
        sender_chat_id: None,
        sender_name_cache: None,
        reply_to_message_id: Some(100),
        forward_origin: None,
        text: Some("Красивый текст"),
        entities: Some(json!([QuoteEntity {
            offset_utf16: 0,
            length_utf16: 14,
            kind: QuoteEntityKind::Bold,
        }])),
        media_type: "text",
        file_id: None,
        file_unique_id: None,
        media_group_id: None,
        special_payload: None,
        is_topic_message: true,
        created_at,
    };
    archive::insert_message(pool, &original).await.unwrap();
    state
        .chat_settings()
        .set_chat_module(
            chat_id,
            slovobot_pro::bot::modules::FeatureModule::Challenges,
            true,
        )
        .await
        .unwrap();
    nofuck::start_or_status(pool, chat_id, user_id, created_at)
        .await
        .unwrap();
    state.active_nofuck.insert((chat_id, user_id));

    let mut payload = json!({
        "chat": {"id": chat_id, "type": "supergroup", "title": "Test Rust Group"},
        "from": {"id": user_id, "is_bot": false, "first_name": "Tester"},
        "message_id": original.message_id,
        "date": edited_at.timestamp(),
        "edit_date": edited_at.timestamp(),
        "text": "/nomat блять"
    });
    for text in ["/nomat блять", "/anek@otherbot блять"] {
        payload["text"] = json!(text);
        let command_edit = serde_json::from_value(payload.clone()).unwrap();
        handle_edited_message(bot.clone(), command_edit, state.clone())
            .await
            .unwrap();
        assert!(state.active_nofuck.contains(&(chat_id, user_id)));
    }
    assert_eq!(state.metrics.commands_total.load(Ordering::Relaxed), 0);

    payload["text"] = json!("😂 блять");
    payload["entities"] = json!([{"type": "code", "offset": 3, "length": 5}]);
    let code_edit = serde_json::from_value(payload.clone()).unwrap();
    handle_edited_message(bot.clone(), code_edit, state.clone())
        .await
        .unwrap();
    assert!(state.active_nofuck.contains(&(chat_id, user_id)));

    payload["text"] = json!("/ блять");
    payload["entities"] = json!([]);
    for _ in 0..2 {
        let edit = serde_json::from_value(payload.clone()).unwrap();
        handle_edited_message(bot.clone(), edit, state.clone())
            .await
            .unwrap();
    }
    let archived = archive::get_message(pool, chat_id, original.message_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(archived.text.as_deref(), Some("/ блять"));
    assert!(archived.entities.is_none());
    assert_eq!(archived.created_at, created_at);
    assert_eq!(archived.reply_to_message_id, original.reply_to_message_id);
    assert_eq!(archived.message_thread_id, original.message_thread_id);
    assert!(archived.is_topic_message);
    let stored_edit_time: DateTime<Utc> =
        sqlx::query_scalar("SELECT edited_at FROM messages WHERE chat_id = $1 AND message_id = $2")
            .bind(chat_id)
            .bind(original.message_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(stored_edit_time, edited_at);

    let challenge: (bool, i32) = sqlx::query_as(
        "SELECT active, violations FROM nofuck_challenges WHERE chat_id = $1 AND user_id = $2",
    )
    .bind(chat_id)
    .bind(user_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(challenge, (false, 1));
    assert!(!state.active_nofuck.contains(&(chat_id, user_id)));
    assert_eq!(
        state
            .metrics
            .nofuck_violations_total
            .load(Ordering::Relaxed),
        1
    );

    archive::apply_message_edit(
        pool,
        &EditedMessage {
            message: original.clone(),
            edited_at: created_at,
        },
    )
    .await
    .unwrap();
    let archived = archive::get_message(pool, chat_id, original.message_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(archived.text.as_deref(), Some("/ блять"));

    let missing_id = original.message_id + 1;
    archive::apply_message_edit(
        pool,
        &EditedMessage {
            message: NewMessage {
                message_id: missing_id,
                text: Some("Старая подпись"),
                ..original
            },
            edited_at,
        },
    )
    .await
    .unwrap();
    let inserted = archive::get_message(pool, chat_id, missing_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(inserted.text.as_deref(), Some("Старая подпись"));
    assert_eq!(inserted.created_at, created_at);

    let media_id = missing_id + 1;
    let mut media = json!({
        "chat": payload["chat"],
        "from": payload["from"],
        "message_id": media_id,
        "date": created_at.timestamp(),
        "edit_date": edited_at.timestamp(),
        "animation": {
            "file_id": "edit-animation", "file_unique_id": "edit-animation-unique",
            "width": 64, "height": 64, "duration": 1, "mime_type": "image/gif", "file_size": 1024
        },
        "caption": "Старая подпись",
        "caption_entities": [{"type": "italic", "offset": 0, "length": 6}]
    });
    for (caption, kind) in [("Старая подпись", "italic"), ("Новая подпись", "bold")]
    {
        media["caption"] = json!(caption);
        media["caption_entities"][0]["type"] = json!(kind);
        let edit: Message = serde_json::from_value(media.clone()).unwrap();
        assert!(edit.animation().is_some());
        handle_edited_message(bot.clone(), edit, state.clone())
            .await
            .unwrap();
        let archived = archive::get_message(pool, chat_id, media_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(archived.text.as_deref(), Some(caption));
        let entities: Vec<QuoteEntity> =
            serde_json::from_value(archived.entities.unwrap()).unwrap();
        let expected = if kind == "italic" {
            QuoteEntityKind::Italic
        } else {
            QuoteEntityKind::Bold
        };
        assert_eq!(entities[0].kind, expected);
    }

    let media_fields = media.as_object_mut().unwrap();
    media_fields.remove("caption");
    media_fields.remove("caption_entities");
    let edit = serde_json::from_value(media).unwrap();
    handle_edited_message(bot.clone(), edit, state.clone())
        .await
        .unwrap();
    let archived = archive::get_message(pool, chat_id, media_id)
        .await
        .unwrap()
        .unwrap();
    assert!(archived.text.is_none());
    assert!(archived.entities.is_none());
    assert_eq!(archived.media_type, "animation");
    assert_eq!(archived.file_id.as_deref(), Some("edit-animation"));

    let dm_id = user_id;
    nofuck::start_or_status(pool, dm_id, user_id, created_at)
        .await
        .unwrap();
    state.active_nofuck.insert((dm_id, user_id));
    let dm = serde_json::from_value(json!({
        "chat": {"id": dm_id, "type": "private", "first_name": "Tester"},
        "from": payload["from"],
        "message_id": media_id,
        "date": created_at.timestamp(),
        "edit_date": edited_at.timestamp(),
        "text": "блять",
        "forward_origin": {"type": "user", "date": created_at.timestamp(), "sender_user": payload["from"]}
    }))
    .unwrap();
    let violations_before_dm = state
        .metrics
        .nofuck_violations_total
        .load(Ordering::Relaxed);
    handle_edited_message(bot.clone(), dm, state.clone())
        .await
        .unwrap();
    assert_eq!(
        state
            .metrics
            .nofuck_violations_total
            .load(Ordering::Relaxed),
        violations_before_dm
    );
    assert!(state.active_nofuck.contains(&(dm_id, user_id)));
    assert!(state.dm_forward_batches.is_empty());
    let archived_dm = archive::get_message(pool, dm_id, media_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(archived_dm.text.as_deref(), Some("блять"));
    assert!(archived_dm.forward_origin.is_some());

    assert_eq!(
        edit_analytics_snapshot(pool, chat_id, user_id).await,
        analytics_before
    );
    assert_eq!(
        state
            .metrics
            .messages_archived_total
            .load(Ordering::Relaxed),
        archived_before
    );
}

async fn edit_analytics_snapshot(pool: &PgPool, chat_id: i64, _user_id: i64) -> Value {
    sqlx::query_scalar(
        r#"
        SELECT jsonb_build_object(
            'user_chat_counters', (SELECT jsonb_agg(c ORDER BY user_id) FROM user_chat_counters c WHERE chat_id = $1),
            'word_stats', (SELECT jsonb_agg(w ORDER BY user_id, word) FROM word_stats w WHERE chat_id = $1),
            'chat_word_stats', (SELECT jsonb_agg(w ORDER BY word) FROM chat_word_stats w WHERE chat_id = $1),
            'media_pool', (SELECT jsonb_agg(m ORDER BY id) FROM media_pool m WHERE source_chat_id = $1)
        )
        "#,
    )
    .bind(chat_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn verify_active_traffic_heals_membership(
    bot: &AppBot,
    state: &AppState,
    chat_id: i64,
    user_id: i64,
) {
    let pool = state.db.pool();
    archive::update_bot_chat_membership(
        pool,
        chat_id,
        "supergroup",
        Some("Test Rust Group"),
        None,
        false,
        "kicked",
        false,
    )
    .await
    .unwrap();
    nofuck::start_or_status(pool, chat_id, user_id, Utc::now())
        .await
        .unwrap();
    state.active_nofuck.remove(&(chat_id, user_id));
    state.known_chats.invalidate(&chat_id);

    let mut payload = json!({
        "chat": {"id": chat_id, "type": "supergroup", "title": "Test Rust Group"},
        "from": {"id": user_id, "is_bot": false, "first_name": "Tester"},
        "message_id": 9030,
        "date": Utc::now().timestamp(),
        "left_chat_member": {"id": state.bot_user_id, "is_bot": true, "first_name": "Test"}
    });
    let leave = serde_json::from_value(payload.clone()).unwrap();
    handle_message(bot.clone(), leave, state.clone())
        .await
        .unwrap();
    assert!(
        archive::get_message(pool, chat_id, 9030)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(stored_membership(pool, chat_id).await.0, "kicked");
    assert!(!state.active_nofuck.contains(&(chat_id, user_id)));

    payload.as_object_mut().unwrap().remove("left_chat_member");
    payload["message_id"] = json!(9031);
    payload["text"] = json!("Бот снова в группе");
    let traffic = serde_json::from_value(payload).unwrap();
    handle_message(bot.clone(), traffic, state.clone())
        .await
        .unwrap();
    assert_eq!(stored_membership(pool, chat_id).await.0, "active");
    assert!(state.active_nofuck.contains(&(chat_id, user_id)));
}

async fn verify_word_stats_backfill(pool: &PgPool, chat_id: i64, user_id: i64) {
    // Pollute DM & user word tables as if pre-v1.1.1 rows existed, then run one-time backfill.
    sqlx::query("DELETE FROM schema_maintenance")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO word_stats (chat_id, user_id, word, cnt, last_used_at) VALUES ($1, $1, 'личноеслово', 5, NOW()) ON CONFLICT DO NOTHING",
    )
    .bind(user_id)
    .execute(pool)
    .await
    .unwrap();

    let single_connection_pool = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(std::time::Duration::from_secs(2))
        .connect_with(pool.connect_options().as_ref().clone())
        .await
        .unwrap();
    assert!(
        db_stats::backfill_word_stats_if_needed(&single_connection_pool, 4)
            .await
            .unwrap()
    );
    // Second startup call must be a no-op.
    assert!(
        !db_stats::backfill_word_stats_if_needed(&single_connection_pool, 4)
            .await
            .unwrap()
    );

    let user_words = db_stats::get_user_top_words(pool, user_id, 50)
        .await
        .unwrap();
    assert!(user_words.iter().all(|w| w.word != "мусорноеслово"));
    assert!(user_words.iter().all(|w| w.word != "личноеслово"));
    let dm_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM word_stats WHERE chat_id > 0")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(dm_rows, 0);
    let dm_counters: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM user_chat_counters WHERE chat_id > 0")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(dm_counters, 0);
    let group_counted: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM messages WHERE chat_id = $1 AND analytics_counted = TRUE",
    )
    .bind(chat_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(group_counted > 0);
}

async fn verify_v1_3_0_rollback_parity_pardon_and_privacy(pool: &PgPool) {
    // 1. Rollback compatibility: a migrator missing the newest additive migration (0016)
    // must succeed against a DB already migrated to 0016 when `ignore_missing` is enabled.
    let base_migrator = sqlx::migrate!("./migrations");
    let mut older_migrations: Vec<_> = base_migrator.migrations.iter().cloned().collect();
    let latest_version = older_migrations.iter().map(|m| m.version).max().unwrap();
    older_migrations.retain(|m| m.version < latest_version);
    let mut rollback_migrator = sqlx::migrate::Migrator {
        migrations: std::borrow::Cow::Owned(older_migrations),
        ..base_migrator
    };
    rollback_migrator.set_ignore_missing(true);
    rollback_migrator
        .run(pool)
        .await
        .expect("older binary migrator must start cleanly against newer additive schema");

    // 2. Concurrent ingest + edit aggregate equality vs SQL-chunked staging backfill.
    let chat_id = -100_991_301i64;
    let user_a = 991_301i64;
    let user_b = 991_302i64;
    let now = Utc::now();

    for stmt in [
        "DELETE FROM messages WHERE chat_id = $1",
        "DELETE FROM word_stats WHERE chat_id = $1",
        "DELETE FROM chat_word_stats WHERE chat_id = $1",
        "DELETE FROM user_chat_counters WHERE chat_id = $1",
        "DELETE FROM nofuck_challenges WHERE chat_id = $1",
    ] {
        sqlx::query(stmt).bind(chat_id).execute(pool).await.unwrap();
    }
    archive::upsert_chat(
        pool,
        chat_id,
        "supergroup",
        Some("v130 Parity"),
        None,
        false,
        true,
    )
    .await
    .unwrap();
    for (uid, name) in [(user_a, "Alice130"), (user_b, "Bob130")] {
        archive::upsert_user(pool, uid, Some(name), name, None, false)
            .await
            .unwrap();
    }

    let mut tasks = Vec::new();
    for idx in 0..16i32 {
        let p = pool.clone();
        let uid = if idx % 2 == 0 { user_a } else { user_b };
        tasks.push(tokio::spawn(async move {
            let text = format!("компилятор сервер телеметрия слово{idx} компилятор");
            let (tokens, wc, chars, emojis, is_cmd) =
                slovobot_pro::features::text::extract_text_stats(Some(&text), 4);
            let inc = CounterIncrement {
                word_count: wc,
                char_count: chars,
                emoji_count: emojis,
                is_command: is_cmd,
                media_type: "text".to_owned(),
                is_reply: false,
                is_forward: false,
                ..Default::default()
            };
            let msg = NewMessage {
                chat_id,
                message_id: 1000 + idx,
                message_thread_id: None,
                user_id: Some(uid),
                sender_chat_id: None,
                sender_name_cache: Some("User"),
                reply_to_message_id: None,
                forward_origin: None,
                text: Some(&text),
                entities: None,
                media_type: "text",
                file_id: None,
                file_unique_id: None,
                media_group_id: None,
                special_payload: None,
                is_topic_message: false,
                created_at: now,
            };
            db_stats::ingest_message_and_analytics(&p, &msg, Some(uid), &inc, &tokens, true)
                .await
                .unwrap();

            if idx % 4 == 0 {
                let edited_text = format!("отредактировано компилятор постгрес слово{idx}");
                let edited_msg = NewMessage {
                    text: Some(&edited_text),
                    ..msg
                };
                let edit = slovobot_pro::db::archive::EditedMessage {
                    message: edited_msg,
                    edited_at: now + Duration::seconds(5),
                };
                db_stats::apply_edited_message_and_analytics(&p, &edit, Some(uid), 4, true)
                    .await
                    .unwrap();
            }
        }));
    }
    for h in tasks {
        h.await.unwrap();
    }

    // DM global stats must read purely from word_stats (user_word_stats is dropped).
    let dm_before = db_stats::get_user_global_stats(pool, user_a).await.unwrap();
    assert!(dm_before.lexicon_size > 0);
    assert!(dm_before.top_words.iter().any(|w| w.word == "компилятор"));

    let live_ws: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT user_id, word, cnt FROM word_stats WHERE chat_id = $1 ORDER BY user_id, word",
    )
    .bind(chat_id)
    .fetch_all(pool)
    .await
    .unwrap();
    let live_cws: Vec<(String, i64)> =
        sqlx::query_as("SELECT word, cnt FROM chat_word_stats WHERE chat_id = $1 ORDER BY word")
            .bind(chat_id)
            .fetch_all(pool)
            .await
            .unwrap();
    let live_ucc: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT user_id, msg_count, word_count FROM user_chat_counters WHERE chat_id = $1 ORDER BY user_id",
    )
    .bind(chat_id)
    .fetch_all(pool)
    .await
    .unwrap();

    db_stats::rebuild_word_stats_from_archive(pool, 4)
        .await
        .unwrap();

    let rebuilt_ws: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT user_id, word, cnt FROM word_stats WHERE chat_id = $1 ORDER BY user_id, word",
    )
    .bind(chat_id)
    .fetch_all(pool)
    .await
    .unwrap();
    let rebuilt_cws: Vec<(String, i64)> =
        sqlx::query_as("SELECT word, cnt FROM chat_word_stats WHERE chat_id = $1 ORDER BY word")
            .bind(chat_id)
            .fetch_all(pool)
            .await
            .unwrap();
    let rebuilt_ucc: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT user_id, msg_count, word_count FROM user_chat_counters WHERE chat_id = $1 ORDER BY user_id",
    )
    .bind(chat_id)
    .fetch_all(pool)
    .await
    .unwrap();

    assert_eq!(
        live_ws, rebuilt_ws,
        "live word_stats must match chunked staging rebuild"
    );
    assert_eq!(
        live_cws, rebuilt_cws,
        "live chat_word_stats must match chunked staging rebuild"
    );
    assert_eq!(
        live_ucc, rebuilt_ucc,
        "live user_chat_counters must match chunked staging rebuild"
    );

    // 3. NoFuck pardon restores broken streak & rule_id cleanly.
    nofuck::start_or_status(pool, chat_id, user_a, now - Duration::seconds(600))
        .await
        .unwrap();
    let viol = nofuck::record_violation(pool, chat_id, user_a, now, None, now, Some("mat_blya"))
        .await
        .unwrap()
        .expect("violation recorded");
    assert_eq!(viol.streak_secs, 600);
    let pardoned =
        nofuck::pardon_last_violation(pool, chat_id, user_a, now + Duration::seconds(10))
            .await
            .unwrap();
    assert_eq!(
        pardoned,
        nofuck::PardonOutcome::Restored {
            restored_secs: 610,
            rule_id: Some("mat_blya".to_owned()),
        }
    );
    assert_eq!(
        nofuck::pardon_last_violation(pool, chat_id, user_a, now + Duration::seconds(15))
            .await
            .unwrap(),
        nofuck::PardonOutcome::AlreadyActive
    );
    assert_eq!(
        nofuck::pardon_last_violation(pool, chat_id, user_b, now)
            .await
            .unwrap(),
        nofuck::PardonOutcome::NothingToPardon
    );
    // Violations older than 48h cannot be pardoned.
    nofuck::start_or_status(pool, chat_id, user_b, now - Duration::hours(72))
        .await
        .unwrap();
    let old_break = now - Duration::hours(50);
    nofuck::record_violation(
        pool,
        chat_id,
        user_b,
        old_break,
        None,
        old_break,
        Some("mat_blya"),
    )
    .await
    .unwrap()
    .expect("old violation recorded");
    assert_eq!(
        nofuck::pardon_last_violation(pool, chat_id, user_b, now)
            .await
            .unwrap(),
        nofuck::PardonOutcome::Expired
    );

    // 4. Privacy redaction helpers (user forget_me, full chat purge, rebuild guard, edit safety).
    let words_before_redact: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(cnt), 0)::bigint FROM word_stats WHERE chat_id = $1 AND user_id = $2",
    )
    .bind(chat_id)
    .bind(user_a)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(words_before_redact > 0);

    let redacted_user = archive::redact_user_texts_in_chat(pool, chat_id, user_a)
        .await
        .unwrap();
    assert_eq!(redacted_user, 8);
    let user_a_texts: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM messages WHERE chat_id = $1 AND user_id = $2 AND text IS NOT NULL",
    )
    .bind(chat_id)
    .bind(user_a)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(user_a_texts, 0);

    // Destructive rebuild must skip once any texts have been redacted so preserved stats survive.
    let skipped = db_stats::rebuild_word_stats_from_archive(pool, 4)
        .await
        .unwrap();
    assert_eq!(
        skipped, 0,
        "rebuild must skip when archive has redacted texts"
    );
    let words_after_rebuild: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(cnt), 0)::bigint FROM word_stats WHERE chat_id = $1 AND user_id = $2",
    )
    .bind(chat_id)
    .bind(user_a)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(words_after_rebuild, words_before_redact);

    // Editing a previously redacted message must NOT double-count words or restore its text.
    let edited_after_redact = archive::EditedMessage {
        message: NewMessage {
            chat_id,
            message_id: 1002,
            message_thread_id: None,
            user_id: Some(user_a),
            sender_chat_id: None,
            sender_name_cache: Some("Alpha"),
            reply_to_message_id: None,
            forward_origin: None,
            text: Some("новое слово после очистки"),
            entities: None,
            media_type: "text",
            file_id: None,
            file_unique_id: None,
            media_group_id: None,
            special_payload: None,
            is_topic_message: false,
            created_at: now,
        },
        edited_at: now + Duration::seconds(20),
    };
    db_stats::apply_edited_message_and_analytics(pool, &edited_after_redact, Some(user_a), 4, true)
        .await
        .unwrap();
    let words_after_redacted_edit: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(cnt), 0)::bigint FROM word_stats WHERE chat_id = $1 AND user_id = $2",
    )
    .bind(chat_id)
    .bind(user_a)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        words_after_redacted_edit, words_before_redact,
        "editing a redacted message must not double-count words"
    );
    let redacted_msg_text: Option<String> =
        sqlx::query_scalar("SELECT text FROM messages WHERE chat_id = $1 AND message_id = 1002")
            .bind(chat_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(
        redacted_msg_text.is_none(),
        "editing a redacted message must keep text redacted (NULL) in archive"
    );

    let redacted_chat = archive::redact_chat_texts(pool, chat_id).await.unwrap();
    assert_eq!(redacted_chat, 8);
}

#[tokio::test]
async fn daily_games_postgres_integration() {
    use chrono::TimeZone;
    use slovobot_pro::db::daily_games::{
        self as db_daily, CallerParticipation, CommitRollOutcome, PrepareRollOutcome,
        RegisterOutcome, UnregisterOutcome,
    };
    use slovobot_pro::features::daily_games::{DailyGameKind, DailyPoolMode, DailyStatsPeriod};

    let Some(db) = maybe_test_db().await else {
        return;
    };
    let pool = db.pool();

    let old_chat_id = -100_990_401_i64;
    let new_chat_id = -100_990_402_i64;
    let u1 = 990_401_i64;
    let u2 = 990_402_i64;
    let u3 = 990_403_i64;

    for cid in [old_chat_id, new_chat_id] {
        sqlx::query("DELETE FROM chats WHERE chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM chat_migrations WHERE old_chat_id = $1 OR new_chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
    }
    archive::upsert_chat(
        pool,
        old_chat_id,
        "group",
        Some("Daily Old"),
        None,
        false,
        true,
    )
    .await
    .unwrap();
    archive::upsert_user(pool, u1, Some("alice_d"), "Алиса", None, false)
        .await
        .unwrap();
    archive::upsert_user(pool, u2, Some("bob_d"), "Боб", None, false)
        .await
        .unwrap();
    archive::upsert_user(pool, u3, None, "Карл", None, false)
        .await
        .unwrap();

    // 1. Default settings & timezone validation.
    let def = db_daily::get_settings(pool, old_chat_id).await.unwrap();
    assert_eq!(def.pool_mode, DailyPoolMode::Reg);
    assert_eq!(def.timezone, "Europe/Moscow");
    assert!(def.sticker_enabled && def.pidor_enabled && def.human_enabled);
    assert!(
        db_daily::set_timezone(pool, old_chat_id, "Mars/Olympus")
            .await
            .unwrap()
            .is_none()
    );
    let tz_set = db_daily::set_timezone(pool, old_chat_id, "Asia/Almaty")
        .await
        .unwrap()
        .expect("valid IANA timezone");
    assert_eq!(tz_set.timezone, "Asia/Almaty");

    // 2. Concurrent first-time registration (4 parallel calls, zero 23505), unreg, rejoin.
    let mut reg_handles = Vec::new();
    for _ in 0..4 {
        let p = pool.clone();
        reg_handles.push(tokio::spawn(async move {
            db_daily::register_participant(&p, old_chat_id, u1)
                .await
                .unwrap()
        }));
    }
    let mut reg_first = 0usize;
    for h in reg_handles {
        if h.await.unwrap() == RegisterOutcome::Registered {
            reg_first += 1;
        }
    }
    assert_eq!(
        reg_first, 1,
        "exactly one concurrent first /reg must report Registered"
    );
    assert_eq!(
        db_daily::unregister_participant(pool, old_chat_id, u1)
            .await
            .unwrap(),
        UnregisterOutcome::Unregistered
    );
    // Explicit /unreg must NOT be silently bypassed by calling prepare_daily_roll.
    let day0 = Utc.with_ymd_and_hms(2026, 12, 9, 12, 0, 0).unwrap();
    match db_daily::prepare_daily_roll(pool, old_chat_id, DailyGameKind::Pidor, Some(u1), day0)
        .await
        .unwrap()
    {
        PrepareRollOutcome::NotEnoughPlayers {
            have,
            caller_opted_out,
            ..
        } => {
            assert_eq!(have, 0);
            assert!(caller_opted_out);
        }
        other => panic!("expected opted-out NotEnoughPlayers, got {other:?}"),
    }
    assert_eq!(
        db_daily::get_caller_participation(pool, old_chat_id, u1)
            .await
            .unwrap(),
        CallerParticipation::OptedOut
    );
    assert_eq!(
        db_daily::register_participant(pool, old_chat_id, u1)
            .await
            .unwrap(),
        RegisterOutcome::Rejoined
    );
    // Newcomer u2 stays Unregistered: prepare_daily_roll must NOT auto-register.
    assert_eq!(
        db_daily::get_caller_participation(pool, old_chat_id, u2)
            .await
            .unwrap(),
        CallerParticipation::Unregistered
    );
    match db_daily::prepare_daily_roll(pool, old_chat_id, DailyGameKind::Pidor, Some(u2), day0)
        .await
        .unwrap()
    {
        PrepareRollOutcome::NotEnoughPlayers {
            have,
            caller_opted_out,
            ..
        } => {
            assert_eq!(have, 1);
            assert!(!caller_opted_out);
        }
        other => panic!("expected NotEnoughPlayers for unregistered u2, got {other:?}"),
    }
    assert_eq!(
        db_daily::get_caller_participation(pool, old_chat_id, u2)
            .await
            .unwrap(),
        CallerParticipation::Unregistered
    );
    assert_eq!(
        db_daily::register_participant(pool, old_chat_id, u2)
            .await
            .unwrap(),
        RegisterOutcome::Registered
    );
    assert_eq!(
        db_daily::get_caller_participation(pool, old_chat_id, u2)
            .await
            .unwrap(),
        CallerParticipation::Registered
    );
    match db_daily::prepare_daily_roll(pool, old_chat_id, DailyGameKind::Pidor, Some(u2), day0)
        .await
        .unwrap()
    {
        PrepareRollOutcome::Candidates { candidates, .. } => {
            assert_eq!(candidates.len(), 2);
        }
        other => panic!("expected Candidates after explicit u2 reg, got {other:?}"),
    }

    // 3. 8-way concurrent commit_daily_roll race: exactly ONE wins with an active reveal lease,
    //    others see InProgress (never triggering a parallel double reveal).
    let day1 = Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap();
    let mut handles = Vec::new();
    for idx in 0..8 {
        let p = pool.clone();
        let chosen = if idx % 2 == 0 { u1 } else { u2 };
        handles.push(tokio::spawn(async move {
            db_daily::commit_daily_roll(
                &p,
                old_chat_id,
                DailyGameKind::Pidor,
                chosen,
                Some(u1),
                day1,
            )
            .await
            .unwrap()
        }));
    }
    let mut rolled_count = 0usize;
    let mut in_progress_count = 0usize;
    let mut winner_day1 = None;
    let mut day1_date = None;
    let mut day1_lease = None;
    for h in handles {
        match h.await.unwrap() {
            CommitRollOutcome::Rolled {
                record,
                lease_token,
                ..
            } => {
                rolled_count += 1;
                winner_day1 = Some(record.winner.user_id);
                day1_date = Some(record.roll_date);
                day1_lease = Some(lease_token);
                assert!(!record.revealed, "newly committed roll starts unrevealed");
            }
            CommitRollOutcome::InProgress => {
                in_progress_count += 1;
            }
            other => panic!("unexpected outcome in concurrent race: {other:?}"),
        }
    }
    assert_eq!(rolled_count, 1, "exactly one concurrent roll must win");
    assert_eq!(in_progress_count, 7);
    let w1 = winner_day1.unwrap();
    let d1 = day1_date.unwrap();
    let lease1 = day1_lease.unwrap();

    // While the reveal lease is active, prepare_daily_roll returns InProgress (no double reveal).
    assert!(matches!(
        db_daily::prepare_daily_roll(pool, old_chat_id, DailyGameKind::Pidor, Some(u2), day1)
            .await
            .unwrap(),
        PrepareRollOutcome::InProgress
    ));

    // A stale/wrong lease token MUST NOT clear or renew the active owner's lease.
    let bogus_token = "00000000-0000-0000-0000-000000000000";
    assert!(
        !db_daily::renew_daily_roll_lease(pool, old_chat_id, DailyGameKind::Pidor, d1, bogus_token)
            .await
            .unwrap()
    );
    db_daily::release_daily_roll_lease(pool, old_chat_id, DailyGameKind::Pidor, d1, bogus_token)
        .await
        .unwrap();
    assert!(matches!(
        db_daily::prepare_daily_roll(pool, old_chat_id, DailyGameKind::Pidor, Some(u2), day1)
            .await
            .unwrap(),
        PrepareRollOutcome::InProgress
    ));

    // Releasing the lease with the true owner token allows exactly one caller to atomically claim
    // a new fenced PendingReveal lease while a second caller sees InProgress again.
    db_daily::release_daily_roll_lease(pool, old_chat_id, DailyGameKind::Pidor, d1, &lease1)
        .await
        .unwrap();
    let lease2 =
        match db_daily::prepare_daily_roll(pool, old_chat_id, DailyGameKind::Pidor, Some(u2), day1)
            .await
            .unwrap()
        {
            PrepareRollOutcome::PendingReveal {
                record,
                lease_token,
                ..
            } => {
                assert_eq!(record.winner.user_id, w1);
                assert_ne!(lease_token, lease1);
                lease_token
            }
            other => panic!("expected PendingReveal after lease release, got {other:?}"),
        };
    assert!(matches!(
        db_daily::prepare_daily_roll(pool, old_chat_id, DailyGameKind::Pidor, Some(u1), day1)
            .await
            .unwrap(),
        PrepareRollOutcome::InProgress
    ));
    assert!(
        !db_daily::renew_daily_roll_lease(pool, old_chat_id, DailyGameKind::Pidor, d1, &lease1)
            .await
            .unwrap(),
        "superseded lease token must fail renewal"
    );
    assert!(
        db_daily::renew_daily_roll_lease(pool, old_chat_id, DailyGameKind::Pidor, d1, &lease2)
            .await
            .unwrap(),
        "current lease owner must succeed renewal"
    );

    // Anti-spoiler: unrevealed roll must NOT appear in stats or records yet.
    let stats_hidden = db_daily::get_stats(
        pool,
        old_chat_id,
        DailyGameKind::Pidor,
        DailyStatsPeriod::Year,
        day1,
    )
    .await
    .unwrap();
    assert_eq!(
        stats_hidden.total_rolls, 0,
        "unrevealed roll must not spoil stats"
    );

    let combo_d1_pidor =
        db_daily::mark_daily_roll_revealed(pool, old_chat_id, DailyGameKind::Pidor, d1, &lease2)
            .await
            .unwrap();
    assert!(!combo_d1_pidor);

    // 4. Same winner on Human the same day triggers dual-title is_combo for Human's reveal,
    //    while Pidor's AlreadyRolled must NOT spoil combo until Human is revealed too.
    let human_day1 =
        db_daily::commit_daily_roll(pool, old_chat_id, DailyGameKind::Human, w1, Some(u2), day1)
            .await
            .unwrap();
    match human_day1 {
        CommitRollOutcome::Rolled {
            record,
            lease_token,
            ..
        } => {
            assert!(
                record.is_combo,
                "same-day dual winner must trigger is_combo on the second revealed game"
            );
            assert_eq!(record.streak_len, 1);
            match db_daily::prepare_daily_roll(
                pool,
                old_chat_id,
                DailyGameKind::Pidor,
                Some(u2),
                day1,
            )
            .await
            .unwrap()
            {
                PrepareRollOutcome::AlreadyRolled(pidor_rec) => {
                    assert!(
                        !pidor_rec.is_combo,
                        "Pidor AlreadyRolled must not spoil combo while Human is still unrevealed"
                    );
                }
                other => panic!("expected AlreadyRolled for Pidor, got {other:?}"),
            }
            db_daily::mark_daily_roll_revealed(
                pool,
                old_chat_id,
                DailyGameKind::Human,
                record.roll_date,
                &lease_token,
            )
            .await
            .unwrap();
            match db_daily::prepare_daily_roll(
                pool,
                old_chat_id,
                DailyGameKind::Pidor,
                Some(u2),
                day1,
            )
            .await
            .unwrap()
            {
                PrepareRollOutcome::AlreadyRolled(pidor_rec) => {
                    assert!(
                        pidor_rec.is_combo,
                        "Pidor AlreadyRolled must show combo once both games are revealed"
                    );
                }
                other => panic!("expected AlreadyRolled for Pidor, got {other:?}"),
            }
        }
        other => panic!("expected Rolled, got {other:?}"),
    }

    // 5. Same winner on Pidor on Day 2 triggers streak_len == 2 («ДУБЛЬ!»).
    let day2 = Utc.with_ymd_and_hms(2026, 12, 11, 12, 0, 0).unwrap();
    let pidor_day2 =
        db_daily::commit_daily_roll(pool, old_chat_id, DailyGameKind::Pidor, w1, Some(u1), day2)
            .await
            .unwrap();
    match pidor_day2 {
        CommitRollOutcome::Rolled {
            record,
            lease_token,
            ..
        } => {
            assert_eq!(record.streak_len, 2);
            assert_eq!(record.total_wins, 2);
            assert!(!record.is_combo);
            db_daily::mark_daily_roll_revealed(
                pool,
                old_chat_id,
                DailyGameKind::Pidor,
                record.roll_date,
                &lease_token,
            )
            .await
            .unwrap();
        }
        other => panic!("expected Rolled on day 2, got {other:?}"),
    }

    // 6. Active pool mode includes active message senders and strictly excludes /unreg users,
    //    and commit_daily_roll rejects an opted-out chosen winner with RetryNeeded (TOCTOU guard).
    db_daily::set_pool_mode(pool, old_chat_id, DailyPoolMode::Active, Some(30))
        .await
        .unwrap();
    db_daily::unregister_participant(pool, old_chat_id, u2)
        .await
        .unwrap();
    let msg_u3 = NewMessage {
        chat_id: old_chat_id,
        message_id: 501,
        message_thread_id: None,
        user_id: Some(u3),
        sender_chat_id: None,
        sender_name_cache: Some("Карл"),
        reply_to_message_id: None,
        forward_origin: None,
        text: Some("привет активный чат"),
        entities: None,
        media_type: "text",
        file_id: None,
        file_unique_id: None,
        media_group_id: None,
        special_payload: None,
        is_topic_message: false,
        created_at: day2,
    };
    db_stats::ingest_message_and_analytics(
        pool,
        &msg_u3,
        Some(u3),
        &CounterIncrement::default(),
        &BTreeMap::new(),
        true,
    )
    .await
    .unwrap();
    let day3 = Utc.with_ymd_and_hms(2026, 12, 12, 12, 0, 0).unwrap();
    match db_daily::commit_daily_roll(pool, old_chat_id, DailyGameKind::Pidor, u2, Some(u3), day3)
        .await
        .unwrap()
    {
        CommitRollOutcome::RetryNeeded => {}
        other => panic!("opted-out winner must trigger RetryNeeded, got {other:?}"),
    }
    let prep =
        db_daily::prepare_daily_roll(pool, old_chat_id, DailyGameKind::Pidor, Some(u3), day3)
            .await
            .unwrap();
    match prep {
        PrepareRollOutcome::Candidates { candidates, .. } => {
            let ids: Vec<i64> = candidates.iter().map(|c| c.user_id).collect();
            assert!(ids.contains(&u1));
            assert!(ids.contains(&u3));
            assert!(
                !ids.contains(&u2),
                "opted-out user u2 must be excluded even in Active mode"
            );
        }
        other => panic!("expected Candidates, got {other:?}"),
    }

    // 7. Stats & Records queries.
    let stats_year = db_daily::get_stats(
        pool,
        old_chat_id,
        DailyGameKind::Pidor,
        DailyStatsPeriod::Year,
        day2,
    )
    .await
    .unwrap();
    assert_eq!(stats_year.total_rolls, 2);
    assert_eq!(stats_year.entries[0].user.user_id, w1);
    assert_eq!(stats_year.entries[0].wins, 2);

    let records = db_daily::get_records(pool, old_chat_id, DailyGameKind::Pidor)
        .await
        .unwrap();
    assert_eq!(records.top_streaks[0].max_streak, 2);
    assert_eq!(records.top_combos[0].combos, 1);

    // 8. Group -> supergroup migration preserves opt-out on conflict and recomputes streaks/combos.
    archive::upsert_chat(
        pool,
        new_chat_id,
        "supergroup",
        Some("Daily New"),
        None,
        false,
        true,
    )
    .await
    .unwrap();
    // u1 opted out in new_chat_id more recently -> must stay opted out after migration!
    db_daily::unregister_participant(pool, new_chat_id, u1)
        .await
        .unwrap();
    archive::migrate_chat_id(pool, old_chat_id, new_chat_id, 4)
        .await
        .unwrap();
    let u1_opted_out: bool = sqlx::query_scalar(
        "SELECT opted_out FROM daily_game_participants WHERE chat_id = $1 AND user_id = $2",
    )
    .bind(new_chat_id)
    .bind(u1)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(
        u1_opted_out,
        "newer opt-out in target chat must survive migration"
    );
    let migrated_settings = db_daily::get_settings(pool, new_chat_id).await.unwrap();
    assert_eq!(migrated_settings.timezone, "Asia/Almaty");
    assert_eq!(migrated_settings.pool_mode, DailyPoolMode::Active);
    let migrated_records = db_daily::get_records(pool, new_chat_id, DailyGameKind::Pidor)
        .await
        .unwrap();
    assert_eq!(migrated_records.total_rolls, 2);
    assert_eq!(migrated_records.top_combos[0].combos, 1);
}

#[tokio::test]
async fn llm_cost_quota_and_kpi_migration_0031_end_to_end() {
    use chrono::NaiveDate;
    use slovobot_pro::db::llm_cost::{
        LlmCallUsage, LlmCostTracker, QUOTA_SCOPE_CHAT, QUOTA_SCOPE_USER, month_start,
        prune_old_quota_and_cost_rows, record_llm_call, record_quota_denial, refresh_bot_kpi_daily,
        refund_quota, try_reserve_quota,
    };

    let Some(db) = maybe_test_db().await else {
        return;
    };
    let pool = db.pool();
    let old_chat_id = -1_009_931_001_i64;
    let new_chat_id = -1_009_931_002_i64;
    let test_user_id = 993_1001i64;
    let today = Utc::now().date_naive();
    let future_day = NaiveDate::from_ymd_opt(2099, 1, 15).unwrap();
    let stale_day = NaiveDate::from_ymd_opt(2020, 1, 1).unwrap();
    let test_model = "test-metered-0031";

    // Clean any leftover test rows first.
    sqlx::query(
        "DELETE FROM public.ai_quota_usage WHERE scope_id IN ($1, $2, $3) OR day IN ($4, $5)",
    )
    .bind(old_chat_id)
    .bind(new_chat_id)
    .bind(test_user_id)
    .bind(future_day)
    .bind(stale_day)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM analytics.llm_usage_chat_monthly WHERE chat_id IN ($1, $2)")
        .bind(old_chat_id)
        .bind(new_chat_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM analytics.llm_usage_daily WHERE model = $1 OR day = $2")
        .bind(test_model)
        .bind(future_day)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM analytics.llm_price WHERE model = $1")
        .bind(test_model)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM analytics.bot_kpi_daily WHERE day = $1")
        .bind(future_day)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM chats WHERE chat_id IN ($1, $2)")
        .bind(old_chat_id)
        .bind(new_chat_id)
        .execute(pool)
        .await
        .unwrap();

    archive::upsert_chat(
        pool,
        old_chat_id,
        "group",
        Some("Cost Old"),
        None,
        false,
        true,
    )
    .await
    .unwrap();
    archive::upsert_chat(
        pool,
        new_chat_id,
        "supergroup",
        Some("Cost New"),
        None,
        false,
        true,
    )
    .await
    .unwrap();

    // 1. Atomic concurrent quota reservation: 6 concurrent callers against limit=3 -> strictly 3 win.
    let mut futs = Vec::new();
    for _ in 0..6 {
        futs.push(try_reserve_quota(
            pool,
            future_day,
            QUOTA_SCOPE_CHAT,
            old_chat_id,
            "ia",
            3,
        ));
    }
    let results = futures_util::future::join_all(futs).await;
    let allowed = results.into_iter().filter(|r| *r.as_ref().unwrap()).count();
    assert_eq!(allowed, 3, "exactly 3 concurrent reservations must succeed");

    record_quota_denial(pool, future_day, QUOTA_SCOPE_CHAT, old_chat_id, "ia")
        .await
        .unwrap();
    record_quota_denial(pool, future_day, QUOTA_SCOPE_USER, test_user_id, "ia")
        .await
        .unwrap();

    // Refund restores 1 slot cleanly and allows exactly 1 more reservation.
    refund_quota(pool, future_day, QUOTA_SCOPE_CHAT, old_chat_id, "ia").await;
    assert!(
        try_reserve_quota(pool, future_day, QUOTA_SCOPE_CHAT, old_chat_id, "ia", 3)
            .await
            .unwrap()
    );
    assert!(
        !try_reserve_quota(pool, future_day, QUOTA_SCOPE_CHAT, old_chat_id, "ia", 3)
            .await
            .unwrap()
    );

    // 2. Seed a metered test price and record metered + subscription calls; verify persistence across reload.
    sqlx::query(
        "INSERT INTO analytics.llm_price (provider, model, valid_from, billing, in_usd_mtok, out_usd_mtok)
         VALUES ('zai', $1, '2026-01-01', 'metered', 1000.0, 1000.0)",
    )
    .bind(test_model)
    .execute(pool)
    .await
    .unwrap();

    let tracker = LlmCostTracker::load(pool, 0.005).await;
    record_llm_call(
        pool,
        &tracker,
        LlmCallUsage {
            day: today,
            chat_id: old_chat_id,
            feature: "ia",
            provider: "zai",
            model: test_model,
            outcome: "ok",
            plan: "free",
            input_tokens: 6_000,
            cached_tokens: 0,
            output_tokens: 0,
            latency_ms: 420,
        },
    )
    .await
    .unwrap();
    record_llm_call(
        pool,
        &tracker,
        LlmCallUsage {
            day: future_day,
            chat_id: old_chat_id,
            feature: "summary",
            provider: "zai",
            model: "glm-5.3",
            outcome: "ok",
            plan: "free",
            input_tokens: 2_000,
            cached_tokens: 0,
            output_tokens: 500,
            latency_ms: 1500,
        },
    )
    .await
    .unwrap();

    let (sub_shadow, sub_cash): (i64, i64) = sqlx::query_as(
        "SELECT shadow_cost_musd, cash_cost_musd FROM analytics.llm_usage_daily
         WHERE day = $1 AND provider = 'zai' AND model = 'glm-5.3'",
    )
    .bind(future_day)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(sub_shadow > 0, "subscription call must track shadow cost");
    assert_eq!(sub_cash, 0, "subscription call must have zero cash cost");

    // Simulated restart: fresh LlmCostTracker::load must hydrate today's metered spend from Postgres.
    let reloaded = LlmCostTracker::load(pool, 0.005).await;
    assert!(
        reloaded.is_budget_exceeded_for(today, "zai", test_model),
        "metered spend above budget must stay blocked after reload"
    );
    assert!(
        !reloaded.is_budget_exceeded_for(today, "zai", "glm-5.3"),
        "subscription model must never be blocked by metered cash budget"
    );

    // 3. Chat migration moves chat-scoped ai_quota_usage (scope=1) and llm_usage_chat_monthly.
    archive::migrate_chat_id(pool, old_chat_id, new_chat_id, 4)
        .await
        .unwrap();
    let migrated_used: i32 = sqlx::query_scalar(
        "SELECT used FROM public.ai_quota_usage WHERE day = $1 AND scope = $2 AND scope_id = $3 AND feature = 'ia'",
    )
    .bind(future_day)
    .bind(QUOTA_SCOPE_CHAT)
    .bind(new_chat_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(migrated_used, 3);
    let migrated_monthly: i32 = sqlx::query_scalar(
        "SELECT requests FROM analytics.llm_usage_chat_monthly WHERE month = $1 AND chat_id = $2 AND feature = 'summary'",
    )
    .bind(month_start(future_day))
    .bind(new_chat_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(migrated_monthly, 1);

    // 4. Daily KPI refresh and retention pruning.
    refresh_bot_kpi_daily(pool, future_day).await.unwrap();
    let kpi_denied_chats: i32 =
        sqlx::query_scalar("SELECT quota_denied_chats FROM analytics.bot_kpi_daily WHERE day = $1")
            .bind(future_day)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(kpi_denied_chats >= 1);

    assert!(
        try_reserve_quota(pool, stale_day, QUOTA_SCOPE_CHAT, new_chat_id, "ia", 5)
            .await
            .unwrap()
    );
    let (pruned_quota, _) = prune_old_quota_and_cost_rows(pool).await.unwrap();
    assert!(pruned_quota >= 1, "stale 2020 quota row must be pruned");

    // Cleanup synthetic test records so other tests see a clean state.
    sqlx::query("DELETE FROM public.ai_quota_usage WHERE scope_id IN ($1, $2, $3) OR day = $4")
        .bind(old_chat_id)
        .bind(new_chat_id)
        .bind(test_user_id)
        .bind(future_day)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM analytics.llm_usage_chat_monthly WHERE chat_id IN ($1, $2)")
        .bind(old_chat_id)
        .bind(new_chat_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM analytics.llm_usage_daily WHERE model = $1 OR day = $2")
        .bind(test_model)
        .bind(future_day)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM analytics.llm_price WHERE model = $1")
        .bind(test_model)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM analytics.bot_kpi_daily WHERE day = $1")
        .bind(future_day)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM chats WHERE chat_id IN ($1, $2)")
        .bind(old_chat_id)
        .bind(new_chat_id)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn profanity_stats_migration_0030_and_backfill_end_to_end() {
    use slovobot_pro::db::profanity::{
        ProfanitySort, get_chat_daily_profanity_highlights, get_chat_profanity_leaderboard,
        run_profanity_backfill_once,
    };
    use slovobot_pro::db::stats::StatsPeriod;

    let Some(db) = maybe_test_db().await else {
        return;
    };
    let pool = db.pool();
    let chat_id = -1_009_930_001_i64;
    let swearer_id = 993_0001i64;
    let clean_id = 993_0002i64;
    let bot_id = 993_0003i64;
    let now = Utc::now();

    sqlx::query("DELETE FROM chats WHERE chat_id = $1")
        .bind(chat_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM users WHERE user_id IN ($1, $2, $3)")
        .bind(swearer_id)
        .bind(clean_id)
        .bind(bot_id)
        .execute(pool)
        .await
        .unwrap();

    archive::upsert_chat(
        pool,
        chat_id,
        "supergroup",
        Some("Mat Backfill Chat"),
        None,
        false,
        true,
    )
    .await
    .unwrap();
    archive::upsert_user(pool, swearer_id, Some("swearer"), "Сапожник", None, false)
        .await
        .unwrap();
    archive::upsert_user(pool, clean_id, Some("saint"), "Святой", None, false)
        .await
        .unwrap();
    archive::upsert_user(pool, bot_id, Some("testbot"), "Бот", None, true)
        .await
        .unwrap();

    // Insert historical messages with swear_counted = FALSE (simulating pre-0030 archive).
    let rows = [
        (
            1i32,
            swearer_id,
            "ну блядь пиздец какая история получилась сегодня вечером",
        ),
        (
            2,
            swearer_id,
            "опять хуйня какая-то приключилась на сервере вчера",
        ),
        (
            3,
            clean_id,
            "отличный солнечный день программирование тестирование проверка стабильности",
        ),
        (
            4,
            clean_id,
            "спокойная беседа без единого грубого выражения сегодня",
        ),
        (5, bot_id, "блядь бот не должен попадать в статистику"),
    ];
    for (msg_id, uid, text) in rows {
        sqlx::query(
            "INSERT INTO messages (chat_id, message_id, user_id, text, media_type, analytics_counted, swear_counted, created_at)
             VALUES ($1, $2, $3, $4, 'text', TRUE, FALSE, $5)",
        )
        .bind(chat_id)
        .bind(msg_id)
        .bind(uid)
        .bind(text)
        .bind(now)
        .execute(pool)
        .await
        .unwrap();
    }
    // Reset backfill completion flag using the exact task name from src/db/profanity.rs
    // so the worker processes our freshly inserted pre-0030 rows even on a reused test DB.
    sqlx::query("DELETE FROM backfill_progress WHERE task_name = 'profanity_v1_11'")
        .execute(pool)
        .await
        .unwrap();

    let single_connection_pool = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(std::time::Duration::from_secs(2))
        .connect_with(pool.connect_options().as_ref().clone())
        .await
        .unwrap();
    let pool = &single_connection_pool;
    run_profanity_backfill_once(pool, 4, None).await.unwrap();

    let (swear_words, swear_msgs): (i64, i64) = sqlx::query_as(
        "SELECT swear_count, swear_msg_count FROM user_chat_counters WHERE chat_id = $1 AND user_id = $2",
    )
    .bind(chat_id)
    .bind(swearer_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(
        swear_words >= 3 && swear_msgs == 2,
        "expected >=3 swear words in 2 messages, got ({swear_words}, {swear_msgs})"
    );

    // A previous release can insert an archive row without setting swear_counted, behind
    // the completed scan's cursor. Re-upgrading must include it without re-counting old rows.
    sqlx::query(
        "INSERT INTO messages (chat_id, message_id, user_id, text, media_type, analytics_counted, created_at)
         VALUES ($1, 0, $2, 'блядь, снова пришлось откатывать релиз', 'text', TRUE, $3)",
    )
    .bind(chat_id)
    .bind(swearer_id)
    .bind(now)
    .execute(pool)
    .await
    .unwrap();
    run_profanity_backfill_once(pool, 4, None).await.unwrap();
    let counted: bool = sqlx::query_scalar(
        "SELECT swear_counted FROM messages WHERE chat_id = $1 AND message_id = 0",
    )
    .bind(chat_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(counted);
    run_profanity_backfill_once(pool, 4, None).await.unwrap();
    let swear_words_after: i64 = sqlx::query_scalar(
        "SELECT swear_count FROM user_chat_counters WHERE chat_id = $1 AND user_id = $2",
    )
    .bind(chat_id)
    .bind(swearer_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(swear_words_after, swear_words + 1);

    let board =
        get_chat_profanity_leaderboard(pool, chat_id, StatsPeriod::Days7, ProfanitySort::Count, 10)
            .await
            .unwrap();
    assert_eq!(board.total_swears, swear_words_after);
    assert!(
        board.rows.iter().all(|e| e.user_id != bot_id),
        "bots must never appear in profanity leaderboard"
    );

    let hl = get_chat_daily_profanity_highlights(pool, chat_id, now.date_naive())
        .await
        .unwrap()
        .expect("daily profanity highlight expected");
    assert_eq!(hl.top_swearer.unwrap().0, "Сапожник");

    sqlx::query("DELETE FROM chats WHERE chat_id = $1")
        .bind(chat_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM users WHERE user_id IN ($1, $2, $3)")
        .bind(swearer_id)
        .bind(clean_id)
        .bind(bot_id)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn achievements_v1_13_lifecycle_and_privacy() {
    use chrono::TimeZone;
    use slovobot_pro::db::achievements::{
        ACHIEVEMENTS_BACKFILL_FINGERPRINT, ACHIEVEMENTS_BACKFILL_TASK, BackfillChatOutcome,
        backfill_chat_achievements, get_achievement_delivery, is_achievement_muted,
        list_pending_rare_chats, mark_achievements_notified, set_achievement_delivery,
        set_achievement_muted, sync_user,
    };
    use slovobot_pro::db::archive::{migrate_chat_id, redact_user_texts_in_chat};
    use slovobot_pro::features::achievements::AchievementDelivery;

    let _serial = ACH_BACKFILL_TEST_LOCK.lock().await;

    let Some(db) = maybe_test_db().await else {
        return;
    };
    let pool = db.pool();

    let old_chat_id = -1_009_910_001_i64;
    let new_chat_id = -1_009_910_002_i64;
    let solo_chat_id = -1_009_910_003_i64;
    let alice = 991_001_i64;
    let bob = 991_002_i64;
    let solo_user = 991_003_i64;

    for cid in [old_chat_id, new_chat_id, solo_chat_id] {
        sqlx::query("DELETE FROM chats WHERE chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM messages WHERE chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM sticker_packs WHERE chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
    }
    sqlx::query("DELETE FROM chat_migrations WHERE old_chat_id = $1")
        .bind(old_chat_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "DELETE FROM users WHERE user_id IN ($1, $2, $3) OR user_id BETWEEN 991101 AND 991110",
    )
    .bind(alice)
    .bind(bob)
    .bind(solo_user)
    .execute(pool)
    .await
    .unwrap();

    archive::upsert_chat(
        pool,
        old_chat_id,
        "group",
        Some("Ach Old"),
        None,
        false,
        true,
    )
    .await
    .unwrap();
    archive::upsert_chat(
        pool,
        new_chat_id,
        "supergroup",
        Some("Ach New"),
        None,
        false,
        true,
    )
    .await
    .unwrap();
    archive::upsert_chat(
        pool,
        solo_chat_id,
        "group",
        Some("Ach NoArchive"),
        None,
        false,
        false,
    )
    .await
    .unwrap();
    sqlx::query("UPDATE chats SET archive_texts = FALSE WHERE chat_id = $1")
        .bind(solo_chat_id)
        .execute(pool)
        .await
        .unwrap();

    archive::upsert_user(pool, alice, Some("alice_ach"), "Алиса", None, false)
        .await
        .unwrap();
    archive::upsert_user(pool, bob, Some("bob_ach"), "Боб", None, false)
        .await
        .unwrap();
    archive::upsert_user(pool, solo_user, Some("solo_ach"), "Соло", None, false)
        .await
        .unwrap();

    let today = Utc::now().date_naive();
    let day_noon = |offset: i64| -> DateTime<Utc> {
        let d = today - chrono::Duration::days(offset);
        Utc.from_utc_datetime(&d.and_hms_opt(12, 0, 0).unwrap())
    };

    // 8 past UTC days x 5 msgs + 1 day x 80 msgs (capped to 40/day => 40 + 40 = 80 total).
    let mut seq = 1_i32;
    for d in 1..=8_i64 {
        let ts = day_noon(d);
        for _ in 0..5 {
            sqlx::query(
                "INSERT INTO messages (chat_id, message_id, user_id, text, analytics_counted, migrated_history, text_redacted, created_at)
                 VALUES ($1, $2, $3, $4, TRUE, FALSE, FALSE, $5)",
            )
            .bind(old_chat_id)
            .bind(seq)
            .bind(alice)
            .bind(format!("msg {seq}"))
            .bind(ts)
            .execute(pool)
            .await
            .unwrap();
            seq += 1;
        }
    }
    let capped_day = day_noon(9);
    for _ in 0..80 {
        sqlx::query(
            "INSERT INTO messages (chat_id, message_id, user_id, text, analytics_counted, migrated_history, text_redacted, created_at)
             VALUES ($1, $2, $3, $4, TRUE, FALSE, FALSE, $5)",
        )
        .bind(old_chat_id)
        .bind(seq)
        .bind(alice)
        .bind(format!("cap {seq}"))
        .bind(capped_day)
        .execute(pool)
        .await
        .unwrap();
        seq += 1;
    }

    // One redacted message on day_noon(9) where cap 40 is already saturated (must NOT become author
    // and must keep capped_total == 80 instead of 81).
    let redacted_msg_id = 5000_i32;
    sqlx::query(
        "INSERT INTO messages (chat_id, message_id, user_id, text, analytics_counted, migrated_history, text_redacted, created_at)
         VALUES ($1, $2, $3, NULL, TRUE, FALSE, TRUE, $4)",
    )
    .bind(old_chat_id)
    .bind(redacted_msg_id)
    .bind(alice)
    .bind(day_noon(9))
    .execute(pool)
    .await
    .unwrap();

    // P1-2: 10 active givers with user_id > alice (991_101..=991_110) must be folded in pass 1 so
    // alice receives rep_favorite lvl 1 with backfilled = TRUE in pass 2.
    let mut g_msg_id = 6000_i32;
    for giver_uid in 991_101_i64..=991_110_i64 {
        archive::upsert_user(
            pool,
            giver_uid,
            None,
            &format!("Giver {giver_uid}"),
            None,
            false,
        )
        .await
        .unwrap();
        for d in 1..=7_i64 {
            let ts = day_noon(d);
            for _ in 0..3 {
                sqlx::query(
                    "INSERT INTO messages (chat_id, message_id, user_id, text, analytics_counted, migrated_history, text_redacted, created_at)
                     VALUES ($1, $2, $3, 'hi', TRUE, FALSE, FALSE, $4)",
                )
                .bind(old_chat_id)
                .bind(g_msg_id)
                .bind(giver_uid)
                .bind(ts)
                .execute(pool)
                .await
                .unwrap();
                g_msg_id += 1;
            }
        }
        sqlx::query(
            "INSERT INTO rep_ledger (chat_id, giver_id, target_id, message_id, delta, self_cost, trigger_text, created_at)
             VALUES ($1, $2, $3, 1, 1, 0, '+', $4)",
        )
        .bind(old_chat_id)
        .bind(giver_uid)
        .bind(alice)
        .bind(day_noon(1))
        .execute(pool)
        .await
        .unwrap();
    }

    let pack = quotes::create_pack_record(pool, old_chat_id, 1, bob, "ach_pack_991", "Ach Pack", 0)
        .await
        .unwrap();
    quotes::record_pack_item(
        pool,
        pack.id,
        "fid-plain",
        "fuid-plain",
        old_chat_id,
        Some(1),
        bob,
        None,
        Some(1),
    )
    .await
    .unwrap();
    quotes::record_pack_item(
        pool,
        pack.id,
        "fid-redacted",
        "fuid-redacted",
        old_chat_id,
        Some(redacted_msg_id),
        bob,
        None,
        Some(2),
    )
    .await
    .unwrap();

    // Mark backfill completed without deleting global progress (safe for parallel PG tests).
    sqlx::query(
        "INSERT INTO backfill_progress (task_name, last_chat_id, last_message_id, processed_rows, fingerprint, completed, updated_at)
         VALUES ($1, 0, 0, 0, $2, TRUE, NOW())
         ON CONFLICT (task_name) DO UPDATE SET completed = TRUE, fingerprint = EXCLUDED.fingerprint, updated_at = NOW()",
    )
    .bind(ACHIEVEMENTS_BACKFILL_TASK)
    .bind(ACHIEVEMENTS_BACKFILL_FINGERPRINT)
    .execute(pool)
    .await
    .unwrap();

    let first = backfill_chat_achievements(pool, old_chat_id, None)
        .await
        .unwrap();
    assert!(
        matches!(first, BackfillChatOutcome::Completed { processed_users } if processed_users > 0),
        "first backfill of old_chat_id must complete with processed_users > 0, got {first:?}"
    );

    let (backfilled, notified_at): (bool, Option<DateTime<Utc>>) = sqlx::query_as(
        "SELECT backfilled, notified_at FROM chat_achievements
         WHERE chat_id = $1 AND user_id = $2 AND achievement_id = 'stats_regular' AND level = 1",
    )
    .bind(old_chat_id)
    .bind(alice)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(backfilled);
    assert!(notified_at.is_none());

    let rep_fav_bf: bool = sqlx::query_scalar(
        "SELECT backfilled FROM chat_achievements
         WHERE chat_id = $1 AND user_id = $2 AND achievement_id = 'rep_favorite' AND level = 1",
    )
    .bind(old_chat_id)
    .bind(alice)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(
        rep_fav_bf,
        "two-pass backfill must unlock rep_favorite for higher-UID givers"
    );

    let capped_total: i32 = sqlx::query_scalar(
        "SELECT capped_msg_total FROM user_chat_achievement_progress
         WHERE chat_id = $1 AND user_id = $2",
    )
    .bind(old_chat_id)
    .bind(alice)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(capped_total, 80, "8*5 + min(80, 40) must equal 80");

    let author_plain: Option<i64> = sqlx::query_scalar(
        "SELECT author_user_id FROM sticker_pack_items
         WHERE pack_id = $1 AND sticker_file_unique_id = 'fuid-plain'",
    )
    .bind(pack.id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(author_plain, Some(alice));
    let author_redacted: Option<i64> = sqlx::query_scalar(
        "SELECT author_user_id FROM sticker_pack_items
         WHERE pack_id = $1 AND sticker_file_unique_id = 'fuid-redacted'",
    )
    .bind(pack.id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(author_redacted, None);

    // Second per-chat backfill run is strictly idempotent (no duplicate or non-backfilled rows).
    let _ = backfill_chat_achievements(pool, old_chat_id, None)
        .await
        .unwrap();
    let fresh_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM chat_achievements WHERE chat_id = $1 AND user_id = $2 AND NOT backfilled",
    )
    .bind(old_chat_id)
    .bind(alice)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(fresh_rows, 0);

    // archive_texts = FALSE skips quotes_in_fund & quotes_golden_voice.
    let solo_pack =
        quotes::create_pack_record(pool, solo_chat_id, 1, bob, "ach_solo_991", "Solo Pack", 0)
            .await
            .unwrap();
    quotes::record_pack_item(
        pool,
        solo_pack.id,
        "fid-solo",
        "fuid-solo",
        solo_chat_id,
        None,
        bob,
        Some(solo_user),
        Some(1),
    )
    .await
    .unwrap();
    sync_user(pool, solo_chat_id, solo_user, false)
        .await
        .unwrap();
    let fund_cnt: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM chat_achievements
         WHERE chat_id = $1 AND user_id = $2
           AND achievement_id IN ('quotes_in_fund', 'quotes_golden_voice')",
    )
    .bind(solo_chat_id)
    .bind(solo_user)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(fund_cnt, 0);

    // Mute + delivery survive migrate_chat_id; fresh non-backfilled unlocked_at beats backfilled.
    set_achievement_muted(pool, old_chat_id, alice, true)
        .await
        .unwrap();
    set_achievement_delivery(pool, old_chat_id, AchievementDelivery::Rare)
        .await
        .unwrap();
    let early_ts = day_noon(30);
    let fresh_ts = day_noon(1);
    sqlx::query(
        "INSERT INTO chat_achievements (chat_id, user_id, achievement_id, level, unlocked_at, notified_at, backfilled)
         VALUES ($1, $2, 'stats_regular', 1, $3, NULL, TRUE)
         ON CONFLICT (chat_id, user_id, achievement_id, level) DO UPDATE
         SET unlocked_at = EXCLUDED.unlocked_at, backfilled = TRUE",
    )
    .bind(new_chat_id)
    .bind(alice)
    .bind(early_ts)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE chat_achievements SET unlocked_at = $3, backfilled = FALSE
         WHERE chat_id = $1 AND user_id = $2 AND achievement_id = 'stats_regular' AND level = 1",
    )
    .bind(old_chat_id)
    .bind(alice)
    .bind(fresh_ts)
    .execute(pool)
    .await
    .unwrap();

    assert!(
        migrate_chat_id(pool, old_chat_id, new_chat_id, 3)
            .await
            .unwrap()
    );
    assert_eq!(
        get_achievement_delivery(pool, new_chat_id).await.unwrap(),
        AchievementDelivery::Rare
    );
    assert!(
        is_achievement_muted(pool, new_chat_id, alice)
            .await
            .unwrap()
    );

    let (merged_bf, merged_at): (bool, DateTime<Utc>) = sqlx::query_as(
        "SELECT backfilled, unlocked_at FROM chat_achievements
         WHERE chat_id = $1 AND user_id = $2 AND achievement_id = 'stats_regular' AND level = 1",
    )
    .bind(new_chat_id)
    .bind(alice)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(!merged_bf);
    assert_eq!(merged_at, fresh_ts);

    // /forget_me nulls sticker_pack_items.author_user_id while keeping mutes & count grants (Fork 5A).
    let redacted = redact_user_texts_in_chat(pool, new_chat_id, alice)
        .await
        .unwrap();
    assert!(redacted >= 1);
    let author_after: Option<i64> = sqlx::query_scalar(
        "SELECT author_user_id FROM sticker_pack_items
         WHERE pack_id = $1 AND sticker_file_unique_id = 'fuid-plain'",
    )
    .bind(pack.id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(author_after, None);
    assert!(
        is_achievement_muted(pool, new_chat_id, alice)
            .await
            .unwrap()
    );

    // 24h rare post cooldown.
    sqlx::query(
        "INSERT INTO chat_achievements (chat_id, user_id, achievement_id, level, unlocked_at, notified_at, backfilled)
         VALUES ($1, $2, 'clean_speech', 1, NOW(), NULL, FALSE)",
    )
    .bind(new_chat_id)
    .bind(bob)
    .execute(pool)
    .await
    .unwrap();
    assert!(
        list_pending_rare_chats(pool)
            .await
            .unwrap()
            .contains(&new_chat_id)
    );
    let marked =
        mark_achievements_notified(pool, new_chat_id, &[(bob, "clean_speech".to_owned(), 1)])
            .await
            .unwrap();
    assert_eq!(marked, 1);
    assert!(
        !list_pending_rare_chats(pool)
            .await
            .unwrap()
            .contains(&new_chat_id)
    );

    for cid in [old_chat_id, new_chat_id, solo_chat_id] {
        sqlx::query("DELETE FROM chats WHERE chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM messages WHERE chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM sticker_packs WHERE chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
    }
    sqlx::query("DELETE FROM chat_migrations WHERE old_chat_id = $1")
        .bind(old_chat_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "DELETE FROM users WHERE user_id IN ($1, $2, $3) OR user_id BETWEEN 991101 AND 991110",
    )
    .bind(alice)
    .bind(bob)
    .bind(solo_user)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn summary_remarks_migration_0035_and_budget_telemetry_roundtrip() {
    use slovobot_pro::db::archive::migrate_chat_id;
    use slovobot_pro::db::llm_cost::{LlmCallUsage, LlmCostTracker, month_start, record_llm_call};

    let Some(db) = maybe_test_db().await else {
        return;
    };
    let pool = db.pool();

    let chat_id = -1_009_935_001_i64;
    let old_chat_id = -1_009_935_002_i64;
    let new_chat_id = -1_009_935_003_i64;
    let legacy_chat_id = -1_009_935_004_i64;
    let summary_date = chrono::Utc::now().date_naive();
    let prev_date = summary_date - chrono::Duration::days(1);
    let budget_test_day = summary_date + chrono::Duration::days(30);
    let budget_test_month = month_start(budget_test_day);

    // Очистка перед стартом (идемпотентный повторный прогон).
    for cid in [chat_id, old_chat_id, new_chat_id, legacy_chat_id] {
        sqlx::query("DELETE FROM analytics.ai_summary_runs WHERE chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM analytics.llm_usage_chat_monthly WHERE chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM chats WHERE chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM chat_migrations WHERE old_chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
    }
    sqlx::query("DELETE FROM analytics.llm_usage_daily WHERE day = $1")
        .bind(budget_test_day)
        .execute(pool)
        .await
        .unwrap();

    // 1. После миграции 0042 дефолт флага daily_summary_remarks_enabled равен TRUE.
    sqlx::query("INSERT INTO chats (chat_id, chat_type, title) VALUES ($1, 'supergroup', $2)")
        .bind(chat_id)
        .bind("Тест 0035: чат с remark-флагом")
        .execute(pool)
        .await
        .unwrap();
    let default_flag: bool =
        sqlx::query_scalar("SELECT daily_summary_remarks_enabled FROM chats WHERE chat_id = $1")
            .bind(chat_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(
        default_flag,
        "после миграции 0042 дефолт daily_summary_remarks_enabled должен быть TRUE"
    );

    // 2. Обновление флага (колонка сохранена для отката на старые образы).
    sqlx::query("UPDATE chats SET daily_summary_remarks_enabled = FALSE WHERE chat_id = $1")
        .bind(chat_id)
        .execute(pool)
        .await
        .unwrap();
    let updated_flag: bool =
        sqlx::query_scalar("SELECT daily_summary_remarks_enabled FROM chats WHERE chat_id = $1")
            .bind(chat_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(!updated_flag);

    // 3. Перенос флага через migrate_chat_id.
    sqlx::query("INSERT INTO chats (chat_id, chat_type, title) VALUES ($1, 'group', $2)")
        .bind(old_chat_id)
        .bind("Тест 0035: старый чат")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE chats SET daily_summary_remarks_enabled = FALSE WHERE chat_id = $1")
        .bind(old_chat_id)
        .execute(pool)
        .await
        .unwrap();
    migrate_chat_id(pool, old_chat_id, new_chat_id, 5)
        .await
        .unwrap();
    let migrated_flag: bool =
        sqlx::query_scalar("SELECT daily_summary_remarks_enabled FROM chats WHERE chat_id = $1")
            .bind(new_chat_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(
        !migrated_flag,
        "migrate_chat_id должен переносить daily_summary_remarks_enabled"
    );

    // 4. ai_summary_runs: запись и чтение nullable-колонок и cost-колонок.
    sqlx::query(
        "INSERT INTO analytics.ai_summary_runs (summary_date, chat_id, provider, model, effort, status, messages_considered, tokens_in, tokens_out, latency_ms, error_class, cached_tokens, reasoning_tokens, visible_output_tokens, billed_tokens_in, billed_tokens_out, attempts_count, shadow_cost_musd, cash_cost_musd) VALUES ($1, $2, 'openai', 'gpt-test-0035', 'low', 'failed', 10, 120, 300, 42, 'invalid_json', NULL, 260, 40, 420, 500, 2, 11, 13)",
    )
    .bind(summary_date)
    .bind(chat_id)
    .execute(pool)
    .await
    .unwrap();
    let row = sqlx::query_as::<
        _,
        (
            Option<i32>,
            Option<i32>,
            Option<i32>,
            Option<i64>,
            Option<i64>,
            Option<i16>,
            Option<i64>,
            Option<i64>,
        ),
    >(
        "SELECT cached_tokens, reasoning_tokens, visible_output_tokens, billed_tokens_in, billed_tokens_out, attempts_count, shadow_cost_musd, cash_cost_musd FROM analytics.ai_summary_runs WHERE chat_id = $1 AND summary_date = $2",
    )
    .bind(chat_id)
    .bind(summary_date)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(row.0, None);
    assert_eq!(row.1, Some(260));
    assert_eq!(row.2, Some(40));
    assert_eq!(row.3, Some(420));
    assert_eq!(row.4, Some(500));
    assert_eq!(row.5, Some(2));
    assert_eq!(row.6, Some(11));
    assert_eq!(row.7, Some(13));

    // Вторая строка: reasoning/visible пропущены (NULL), как при day_type=empty.
    sqlx::query(
        "INSERT INTO analytics.ai_summary_runs (summary_date, chat_id, provider, model, effort, status, messages_considered, tokens_in, tokens_out, latency_ms, error_class, cached_tokens, reasoning_tokens, visible_output_tokens, billed_tokens_in, billed_tokens_out, attempts_count, shadow_cost_musd, cash_cost_musd) VALUES ($1, $2, 'openai', 'gpt-test-0035', 'low', 'ok', 5, 80, 100, 9, NULL, NULL, NULL, NULL, 80, 100, 1, 0, 0)",
    )
    .bind(prev_date)
    .bind(chat_id)
    .execute(pool)
    .await
    .unwrap();
    let row2 = sqlx::query_as::<
        _,
        (
            Option<i32>,
            Option<i32>,
            Option<i32>,
            Option<i64>,
            Option<i64>,
            Option<i16>,
            Option<i64>,
            Option<i64>,
        ),
    >(
        "SELECT cached_tokens, reasoning_tokens, visible_output_tokens, billed_tokens_in, billed_tokens_out, attempts_count, shadow_cost_musd, cash_cost_musd FROM analytics.ai_summary_runs WHERE chat_id = $1 AND summary_date = $2",
    )
    .bind(chat_id)
    .bind(prev_date)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(row2.0, None);
    assert_eq!(row2.1, None);
    assert_eq!(row2.2, None);
    assert_eq!(row2.3, Some(80));
    assert_eq!(row2.4, Some(100));
    assert_eq!(row2.5, Some(1));
    assert_eq!(row2.6, Some(0));
    assert_eq!(row2.7, Some(0));

    // 4b. Строка pre-0035: INSERT без всех 8 новых колонок, все они должны
    //     остаться NULL при чтении из таблицы и из представления.
    sqlx::query("INSERT INTO chats (chat_id, chat_type, title) VALUES ($1, 'supergroup', $2)")
        .bind(legacy_chat_id)
        .bind("Тест 0035: чат до миграции")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO analytics.ai_summary_runs (summary_date, chat_id, provider, model, effort, status, messages_considered, tokens_in, tokens_out, latency_ms, error_class) VALUES ($1, $2, 'openai', 'gpt-test-0035', 'low', 'ok', 3, 50, 60, 7, NULL)",
    )
    .bind(prev_date)
    .bind(legacy_chat_id)
    .execute(pool)
    .await
    .unwrap();
    let legacy_row = sqlx::query_as::<
        _,
        (
            Option<i32>,
            Option<i32>,
            Option<i32>,
            Option<i64>,
            Option<i64>,
            Option<i16>,
            Option<i64>,
            Option<i64>,
        ),
    >(
        "SELECT cached_tokens, reasoning_tokens, visible_output_tokens, billed_tokens_in, billed_tokens_out, attempts_count, shadow_cost_musd, cash_cost_musd FROM analytics.ai_summary_runs WHERE chat_id = $1 AND summary_date = $2",
    )
    .bind(legacy_chat_id)
    .bind(prev_date)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(legacy_row, (None, None, None, None, None, None, None, None));
    let legacy_view_row = sqlx::query_as::<
        _,
        (
            Option<i32>,
            Option<i32>,
            Option<i32>,
            Option<i64>,
            Option<i64>,
            Option<i16>,
            Option<i64>,
            Option<i64>,
            Option<String>,
        ),
    >(
        "SELECT cached_tokens, reasoning_tokens, visible_output_tokens, billed_tokens_in, billed_tokens_out, attempts_count, shadow_cost_musd, cash_cost_musd, chat_title FROM analytics.ai_summary_runs_v WHERE chat_id = $1 AND summary_date = $2",
    )
    .bind(legacy_chat_id)
    .bind(prev_date)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        legacy_view_row,
        (
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some("Тест 0035: чат до миграции".to_owned()),
        )
    );

    // 5. То же через представление analytics.ai_summary_runs_v.
    let view_row = sqlx::query_as::<
        _,
        (
            Option<i32>,
            Option<i32>,
            Option<i32>,
            Option<i64>,
            Option<i64>,
            Option<i16>,
            Option<i64>,
            Option<i64>,
            Option<String>,
        ),
    >(
        "SELECT cached_tokens, reasoning_tokens, visible_output_tokens, billed_tokens_in, billed_tokens_out, attempts_count, shadow_cost_musd, cash_cost_musd, chat_title FROM analytics.ai_summary_runs_v WHERE chat_id = $1 AND summary_date = $2",
    )
    .bind(chat_id)
    .bind(summary_date)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(view_row.1, Some(260));
    assert_eq!(view_row.2, Some(40));
    assert_eq!(view_row.3, Some(420));
    assert_eq!(view_row.4, Some(500));
    assert_eq!(
        view_row.8,
        Some("Тест 0035: чат с remark-флагом".to_owned())
    );

    // 6. LlmCostTracker::load + record_llm_call + is_budget_exceeded_for.
    let tracker = LlmCostTracker::load(pool, 1.0).await;
    let usage = LlmCallUsage {
        day: budget_test_day,
        chat_id,
        feature: "summary",
        provider: "gemini",
        model: "gemini-4-neon",
        outcome: "error",
        plan: "free",
        input_tokens: 1_000_000,
        cached_tokens: 0,
        output_tokens: 100_000,
        latency_ms: 10,
    };
    let (shadow, cash) = record_llm_call(pool, &tracker, usage)
        .await
        .expect("record_llm_call");
    assert!(shadow > 1_000_000 && cash == shadow);

    // Metered-модель блокируется при превышении дневного лимита; subscription-модель нет.
    assert!(tracker.is_budget_exceeded_for(budget_test_day, "gemini", "gemini-4-neon"));
    assert!(!tracker.is_budget_exceeded_for(budget_test_day, "zai", "glm-5.3"));

    // 7. Полная очистка тестовых строк.
    sqlx::query("DELETE FROM analytics.llm_usage_daily WHERE day = $1")
        .bind(budget_test_day)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM analytics.llm_usage_chat_monthly WHERE month = $1 AND chat_id = $2")
        .bind(budget_test_month)
        .bind(chat_id)
        .execute(pool)
        .await
        .unwrap();
    for cid in [chat_id, old_chat_id, new_chat_id, legacy_chat_id] {
        sqlx::query("DELETE FROM analytics.ai_summary_runs WHERE chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM analytics.llm_usage_chat_monthly WHERE chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM chats WHERE chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM chat_migrations WHERE old_chat_id = $1")
            .bind(cid)
            .execute(pool)
            .await
            .unwrap();
    }
}

static ACH_BACKFILL_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn achievements_v1_14_resumable_backfill_and_fencing() {
    use chrono::TimeZone;
    use slovobot_pro::db::achievements::{
        ACHIEVEMENTS_BACKFILL_FINGERPRINT, ACHIEVEMENTS_BACKFILL_TASK, BackfillChatOutcome,
        BackfillHookPoint, advance_backfill_cursor_fenced, backfill_chat_achievements_with_hook,
        complete_backfill_progress_fenced, init_backfill_progress_fenced, is_backfill_completed,
        run_achievements_backfill, run_achievements_backfill_with_hook,
    };
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio_util::sync::CancellationToken;

    let _serial = ACH_BACKFILL_TEST_LOCK.lock().await;

    let Some(db) = maybe_test_db().await else {
        return;
    };
    let pool = db.pool();

    const CHAT_A: i64 = -1_009_920_002;
    const CHAT_B: i64 = -1_009_920_001;
    const CHAT_DEL: i64 = -1_009_920_003;
    const OLD_GRP: i64 = -555_920_001;
    const NEW_SGRP: i64 = -1_009_920_999;
    const ALICE: i64 = 992_001;
    const BOB: i64 = 992_002;

    async fn drop_fail_triggers(pool: &sqlx::PgPool) {
        for sql in [
            "DROP TRIGGER IF EXISTS trg_ach_v114_fail_p1 ON user_chat_achievement_progress",
            "DROP TRIGGER IF EXISTS trg_ach_v114_fail_p2 ON chat_achievements",
            "DROP FUNCTION IF EXISTS ach_v114_fail_chat_a()",
        ] {
            let _ = sqlx::query(sql).execute(pool).await;
        }
    }

    async fn cleanup(pool: &sqlx::PgPool) {
        drop_fail_triggers(pool).await;
        let chats = [CHAT_A, CHAT_B, CHAT_DEL, OLD_GRP, NEW_SGRP];
        for cid in chats {
            let _ = sqlx::query(
                "DELETE FROM chat_migrations WHERE old_chat_id = $1 OR new_chat_id = $1",
            )
            .bind(cid)
            .execute(pool)
            .await;
            for sql in [
                "DELETE FROM sticker_packs WHERE chat_id = $1",
                "DELETE FROM chat_achievements WHERE chat_id = $1",
                "DELETE FROM user_chat_achievement_progress WHERE chat_id = $1",
                "DELETE FROM rep_ledger WHERE chat_id = $1",
                "DELETE FROM messages WHERE chat_id = $1",
                "DELETE FROM chats WHERE chat_id = $1",
            ] {
                let _ = sqlx::query(sql).bind(cid).execute(pool).await;
            }
        }
        let _ = sqlx::query("DELETE FROM users WHERE user_id BETWEEN 992001 AND 992012")
            .execute(pool)
            .await;
        let _ = sqlx::query(
            "INSERT INTO backfill_progress (task_name, last_chat_id, last_message_id, processed_rows, fingerprint, completed, updated_at)
             VALUES ($1, 0, 0, 0, $2, TRUE, NOW())
             ON CONFLICT (task_name) DO UPDATE SET last_chat_id = 0, last_message_id = 0, processed_rows = 0, fingerprint = EXCLUDED.fingerprint, completed = TRUE, updated_at = NOW()",
        )
        .bind(ACHIEVEMENTS_BACKFILL_TASK)
        .bind(ACHIEVEMENTS_BACKFILL_FINGERPRINT)
        .execute(pool)
        .await;
    }

    async fn set_progress(
        pool: &sqlx::PgPool,
        last_chat_id: i64,
        completed: bool,
        fingerprint: &str,
    ) {
        sqlx::query(
            "INSERT INTO backfill_progress (task_name, last_chat_id, last_message_id, processed_rows, fingerprint, completed, updated_at)
             VALUES ($1, $2, 0, 0, $3, $4, NOW())
             ON CONFLICT (task_name) DO UPDATE SET last_chat_id = EXCLUDED.last_chat_id, last_message_id = 0, processed_rows = 0, fingerprint = EXCLUDED.fingerprint, completed = EXCLUDED.completed, updated_at = NOW()",
        )
        .bind(ACHIEVEMENTS_BACKFILL_TASK)
        .bind(last_chat_id)
        .bind(fingerprint)
        .bind(completed)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn seed_day_messages(
        pool: &sqlx::PgPool,
        chat_id: i64,
        user_id: i64,
        days: i64,
        per_day: i32,
        id_base: i32,
    ) {
        let today = Utc::now().date_naive();
        for day in 1..=days {
            let d = today - chrono::Duration::days(day);
            let ts = Utc.from_utc_datetime(&d.and_hms_opt(12, 0, 0).unwrap());
            for m in 0..per_day {
                let msg_id = id_base + ((day - 1) as i32) * 10 + m;
                sqlx::query(
                    "INSERT INTO messages (chat_id, message_id, user_id, text, analytics_counted, migrated_history, text_redacted, created_at)
                     VALUES ($1, $2, $3, 'ach seed', TRUE, FALSE, FALSE, $4)",
                )
                .bind(chat_id)
                .bind(msg_id)
                .bind(user_id)
                .bind(ts)
                .execute(pool)
                .await
                .unwrap();
            }
        }
    }

    cleanup(pool).await;

    archive::upsert_chat(pool, CHAT_A, "group", Some("Group A"), None, false, true)
        .await
        .unwrap();
    archive::upsert_chat(pool, CHAT_B, "group", Some("Group B"), None, false, true)
        .await
        .unwrap();
    for uid in ALICE..=992_012 {
        archive::upsert_user(pool, uid, Some(&format!("u{uid}")), "First", None, false)
            .await
            .unwrap();
    }

    // ALICE: 8 past UTC days x 3 messages (msg ids 1..=80, includes id=1 for quote item).
    seed_day_messages(pool, CHAT_A, ALICE, 8, 3, 1).await;
    // BOB: 8 past UTC days x 3 messages.
    seed_day_messages(pool, CHAT_A, BOB, 8, 3, 1000).await;
    // 10 active givers with user_id > ALICE + rep_ledger rows pointing at ALICE.
    for giver in 992_003_i64..=992_012_i64 {
        let offset = (giver - 992_003) as i32;
        seed_day_messages(pool, CHAT_A, giver, 7, 3, 2000 + offset * 100).await;
        sqlx::query(
            "INSERT INTO rep_ledger (chat_id, giver_id, target_id, message_id, delta, self_cost, trigger_text, created_at)
             VALUES ($1, $2, $3, 1, 1, 0, '+', NOW())",
        )
        .bind(CHAT_A)
        .bind(giver)
        .bind(ALICE)
        .execute(pool)
        .await
        .unwrap();
    }

    // Sticker pack item with author_user_id = NULL pointing to ALICE's message_id=1.
    let pack = quotes::create_pack_record(pool, CHAT_A, 1, ALICE, "ach_v114_pack", "Title", 0)
        .await
        .unwrap();
    quotes::record_pack_item(
        pool,
        pack.id,
        "fid-v114",
        "fuid-v114",
        CHAT_A,
        Some(1),
        ALICE,
        None,
        Some(1),
    )
    .await
    .unwrap();

    seed_day_messages(pool, CHAT_B, BOB, 8, 3, 1).await;

    // 1. All 5 cancellation points must never advance cursor or set completed = TRUE.
    for stage in 0..5u8 {
        set_progress(pool, CHAT_A - 1, false, ACHIEVEMENTS_BACKFILL_FINGERPRINT).await;
        let hit = Arc::new(AtomicBool::new(false));
        let hit_check = Arc::clone(&hit);
        let tok = CancellationToken::new();

        let _ = run_achievements_backfill_with_hook(pool, Some(tok.clone()), move |pt| {
            let hit = Arc::clone(&hit);
            let tok = tok.clone();
            async move {
                let fire = match pt {
                    BackfillHookPoint::BeforeQuoteAuthorUpdate { chat_id, .. } => {
                        stage == 0 && chat_id == CHAT_A
                    }
                    BackfillHookPoint::BeforePass1User { chat_id, .. } => {
                        stage == 1 && chat_id == CHAT_A
                    }
                    BackfillHookPoint::BetweenPasses { chat_id } => stage == 2 && chat_id == CHAT_A,
                    BackfillHookPoint::BeforePass2User { chat_id, .. } => {
                        stage == 3 && chat_id == CHAT_A
                    }
                    BackfillHookPoint::BeforeCursorSave { chat_id, .. } => {
                        stage == 4 && chat_id == CHAT_A
                    }
                };
                if fire {
                    hit.store(true, Ordering::SeqCst);
                    tok.cancel();
                }
                Ok(())
            }
        })
        .await
        .unwrap();

        assert!(
            hit_check.load(Ordering::SeqCst),
            "stage {stage}: hook did not fire"
        );
        let (last_chat_id, completed): (i64, bool) = sqlx::query_as(
            "SELECT last_chat_id, completed FROM backfill_progress WHERE task_name = $1",
        )
        .bind(ACHIEVEMENTS_BACKFILL_TASK)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(last_chat_id, CHAT_A - 1, "stage {stage}: cursor moved");
        assert!(!completed, "stage {stage}: marked completed prematurely");
    }

    // 2. Clear prior CHAT_A/CHAT_B state so resume proof is non-vacuous; cancel mid-Pass 1.
    let wipe_chats: Vec<i64> = vec![CHAT_A, CHAT_B];
    for sql in [
        "DELETE FROM chat_achievements WHERE chat_id = ANY($1)",
        "DELETE FROM user_chat_achievement_progress WHERE chat_id = ANY($1)",
    ] {
        sqlx::query(sql)
            .bind(&wipe_chats)
            .execute(pool)
            .await
            .unwrap();
    }
    set_progress(pool, CHAT_A - 1, false, ACHIEVEMENTS_BACKFILL_FINGERPRINT).await;
    let counter = Arc::new(AtomicUsize::new(0));
    let hit = Arc::new(AtomicBool::new(false));
    let tok = CancellationToken::new();
    let hit_check = Arc::clone(&hit);
    let _ = run_achievements_backfill_with_hook(pool, Some(tok.clone()), move |pt| {
        let hit = Arc::clone(&hit);
        let tok = tok.clone();
        let counter = Arc::clone(&counter);
        async move {
            if let BackfillHookPoint::BeforePass1User { chat_id, .. } = pt
                && chat_id == CHAT_A
            {
                let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                if n == 5 {
                    hit.store(true, Ordering::SeqCst);
                    tok.cancel();
                }
            }
            Ok(())
        }
    })
    .await
    .unwrap();
    assert!(hit_check.load(Ordering::SeqCst));
    let pre_resume_rep_fav: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM chat_achievements
         WHERE chat_id = $1 AND user_id = $2 AND achievement_id = 'rep_favorite'",
    )
    .bind(CHAT_A)
    .bind(ALICE)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        pre_resume_rep_fav, 0,
        "rep_favorite must not exist before resume run completes"
    );

    let _ = run_achievements_backfill_with_hook(pool, None, |_| async { Ok(()) })
        .await
        .unwrap();

    let (rep_level, rep_bf, rep_notified): (i16, bool, Option<DateTime<Utc>>) = sqlx::query_as(
        "SELECT level, backfilled, notified_at FROM chat_achievements
         WHERE chat_id = $1 AND user_id = $2 AND achievement_id = 'rep_favorite'",
    )
    .bind(CHAT_A)
    .bind(ALICE)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(rep_level, 1);
    assert!(rep_bf);
    assert!(rep_notified.is_none());

    let capped_total: i32 = sqlx::query_scalar(
        "SELECT capped_msg_total FROM user_chat_achievement_progress
         WHERE chat_id = $1 AND user_id = $2",
    )
    .bind(CHAT_A)
    .bind(ALICE)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(capped_total, 24);

    let last_chat_id: i64 =
        sqlx::query_scalar("SELECT last_chat_id FROM backfill_progress WHERE task_name = $1")
            .bind(ACHIEVEMENTS_BACKFILL_TASK)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(
        last_chat_id >= CHAT_B,
        "CHAT_B must be processed after resume"
    );

    // 3. Chat deleted mid-Pass 1 finishes cleanly with Completed { processed_users: 0 }.
    archive::upsert_chat(
        pool,
        CHAT_DEL,
        "group",
        Some("Group Del"),
        None,
        false,
        true,
    )
    .await
    .unwrap();
    seed_day_messages(pool, CHAT_DEL, ALICE, 1, 1, 1).await;
    let p_del = pool.clone();
    let del_hit = Arc::new(AtomicBool::new(false));
    let del_hit_check = Arc::clone(&del_hit);
    let outcome = backfill_chat_achievements_with_hook(pool, CHAT_DEL, None, move |pt| {
        let del_hit = Arc::clone(&del_hit);
        let p_del = p_del.clone();
        async move {
            if let BackfillHookPoint::BeforePass1User { chat_id, .. } = pt
                && chat_id == CHAT_DEL
            {
                del_hit.store(true, Ordering::SeqCst);
                sqlx::query("DELETE FROM chats WHERE chat_id = $1")
                    .bind(CHAT_DEL)
                    .execute(&p_del)
                    .await
                    .unwrap();
            }
            Ok(())
        }
    })
    .await
    .unwrap();
    assert!(del_hit_check.load(Ordering::SeqCst));
    assert_eq!(
        outcome,
        BackfillChatOutcome::Completed { processed_users: 0 }
    );

    // 4. Idempotent upgrade repair from v1.13.0 (premature completed = TRUE).
    set_progress(pool, i64::MAX, true, "v1.13.0-mvp20").await;
    assert!(!is_backfill_completed(pool).await.unwrap());

    sqlx::query("DELETE FROM chat_achievements WHERE chat_id = $1 AND user_id = $2")
        .bind(CHAT_A)
        .bind(ALICE)
        .execute(pool)
        .await
        .unwrap();

    let fixed_unlocked = Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, 0).unwrap();
    sqlx::query(
        "INSERT INTO chat_achievements (chat_id, user_id, achievement_id, level, unlocked_at, backfilled, notified_at)
         VALUES ($1, $2, 'stats_regular', 1, $3, FALSE, $3),
                ($1, $2, 'rep_favorite', 1, $3, FALSE, NULL)
         ON CONFLICT (chat_id, user_id, achievement_id, level) DO UPDATE SET
            unlocked_at = EXCLUDED.unlocked_at, backfilled = FALSE, notified_at = EXCLUDED.notified_at",
    )
    .bind(CHAT_A)
    .bind(BOB)
    .bind(fixed_unlocked)
    .execute(pool)
    .await
    .unwrap();

    let _ = run_achievements_backfill_with_hook(pool, None, |_| async { Ok(()) })
        .await
        .unwrap();

    let (done, fp, repaired_cursor): (bool, String, i64) = sqlx::query_as(
        "SELECT completed, fingerprint, last_chat_id FROM backfill_progress WHERE task_name = $1",
    )
    .bind(ACHIEVEMENTS_BACKFILL_TASK)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(done);
    assert_eq!(fp, ACHIEVEMENTS_BACKFILL_FINGERPRINT);
    assert!(repaired_cursor >= CHAT_B);

    let (alice_sr_bf, alice_sr_notified): (bool, Option<DateTime<Utc>>) = sqlx::query_as(
        "SELECT backfilled, notified_at FROM chat_achievements
         WHERE chat_id = $1 AND user_id = $2 AND achievement_id = 'stats_regular' AND level = 1",
    )
    .bind(CHAT_A)
    .bind(ALICE)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(alice_sr_bf);
    assert!(alice_sr_notified.is_none());

    let (alice_rf_bf, alice_rf_notified): (bool, Option<DateTime<Utc>>) = sqlx::query_as(
        "SELECT backfilled, notified_at FROM chat_achievements
         WHERE chat_id = $1 AND user_id = $2 AND achievement_id = 'rep_favorite' AND level = 1",
    )
    .bind(CHAT_A)
    .bind(ALICE)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(alice_rf_bf);
    assert!(alice_rf_notified.is_none());

    type AchStateRow = (String, DateTime<Utc>, bool, Option<DateTime<Utc>>);
    let bob_rows: Vec<AchStateRow> = sqlx::query_as(
        "SELECT achievement_id, unlocked_at, backfilled, notified_at
         FROM chat_achievements
         WHERE chat_id = $1 AND user_id = $2 AND achievement_id IN ('stats_regular', 'rep_favorite')
         ORDER BY achievement_id",
    )
    .bind(CHAT_A)
    .bind(BOB)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(bob_rows.len(), 2);
    assert_eq!(
        bob_rows[0],
        ("rep_favorite".to_owned(), fixed_unlocked, false, None)
    );
    assert_eq!(
        bob_rows[1],
        (
            "stats_regular".to_owned(),
            fixed_unlocked,
            false,
            Some(fixed_unlocked)
        )
    );

    // 5. Advisory-lock fencing rejects writes when connection does not hold the lock.
    let before: (i64, String, bool) = sqlx::query_as(
        "SELECT last_chat_id, fingerprint, completed FROM backfill_progress WHERE task_name = $1",
    )
    .bind(ACHIEVEMENTS_BACKFILL_TASK)
    .fetch_one(pool)
    .await
    .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    assert!(
        init_backfill_progress_fenced(&mut conn, CHAT_A, ACHIEVEMENTS_BACKFILL_FINGERPRINT)
            .await
            .is_err()
    );
    assert!(
        advance_backfill_cursor_fenced(&mut conn, CHAT_A, 7)
            .await
            .is_err()
    );
    assert!(complete_backfill_progress_fenced(&mut conn).await.is_err());
    drop(conn);
    let after: (i64, String, bool) = sqlx::query_as(
        "SELECT last_chat_id, fingerprint, completed FROM backfill_progress WHERE task_name = $1",
    )
    .bind(ACHIEVEMENTS_BACKFILL_TASK)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(before, after);

    // 6. Real SQL errors via triggers in Pass 1 and Pass 2 must fail without advancing cursor, then recover.
    sqlx::query(
        "CREATE OR REPLACE FUNCTION ach_v114_fail_chat_a() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'ach_v114_forced_failure'; END; $$;",
    )
    .execute(pool)
    .await
    .unwrap();

    // Pass 1 SQL error trigger on user_chat_achievement_progress for CHAT_A.
    sqlx::query(
        "CREATE TRIGGER trg_ach_v114_fail_p1 BEFORE INSERT OR UPDATE ON user_chat_achievement_progress
         FOR EACH ROW WHEN (NEW.chat_id = -1009920002) EXECUTE FUNCTION ach_v114_fail_chat_a();",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM user_chat_achievement_progress WHERE chat_id = $1")
        .bind(CHAT_A)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM chat_achievements WHERE chat_id = $1")
        .bind(CHAT_A)
        .execute(pool)
        .await
        .unwrap();
    set_progress(pool, CHAT_A - 1, false, ACHIEVEMENTS_BACKFILL_FINGERPRINT).await;
    let p1_res = run_achievements_backfill_with_hook(pool, None, |_| async { Ok(()) }).await;
    sqlx::query("DROP TRIGGER IF EXISTS trg_ach_v114_fail_p1 ON user_chat_achievement_progress")
        .execute(pool)
        .await
        .unwrap();
    assert!(p1_res.is_err(), "Pass 1 SQL trigger error must propagate");
    let (p1_cursor, p1_completed): (i64, bool) = sqlx::query_as(
        "SELECT last_chat_id, completed FROM backfill_progress WHERE task_name = $1",
    )
    .bind(ACHIEVEMENTS_BACKFILL_TASK)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(p1_cursor, CHAT_A - 1);
    assert!(!p1_completed);

    // Pass 2 SQL error trigger on chat_achievements for CHAT_A.
    sqlx::query(
        "CREATE TRIGGER trg_ach_v114_fail_p2 BEFORE INSERT OR UPDATE ON chat_achievements
         FOR EACH ROW WHEN (NEW.chat_id = -1009920002) EXECUTE FUNCTION ach_v114_fail_chat_a();",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM chat_achievements WHERE chat_id = $1")
        .bind(CHAT_A)
        .execute(pool)
        .await
        .unwrap();
    set_progress(pool, CHAT_A - 1, false, ACHIEVEMENTS_BACKFILL_FINGERPRINT).await;
    let p2_res = run_achievements_backfill_with_hook(pool, None, |_| async { Ok(()) }).await;
    drop_fail_triggers(pool).await;
    assert!(p2_res.is_err(), "Pass 2 SQL trigger error must propagate");
    let (p2_cursor, p2_completed): (i64, bool) = sqlx::query_as(
        "SELECT last_chat_id, completed FROM backfill_progress WHERE task_name = $1",
    )
    .bind(ACHIEVEMENTS_BACKFILL_TASK)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(p2_cursor, CHAT_A - 1);
    assert!(!p2_completed);

    run_achievements_backfill_with_hook(pool, None, |_| async { Ok(()) })
        .await
        .expect("rerun after dropping SQL triggers must succeed");
    let (rec_cursor, rec_completed): (i64, bool) = sqlx::query_as(
        "SELECT last_chat_id, completed FROM backfill_progress WHERE task_name = $1",
    )
    .bind(ACHIEVEMENTS_BACKFILL_TASK)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(rec_cursor >= CHAT_B);
    assert!(rec_completed);

    // 7. Busy advisory lock returns Ok(0) without modifying backfill_progress.
    {
        let mut lock_conn = pool.acquire().await.unwrap();
        let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(0x51A0_B070_0013_0034_i64)
            .fetch_one(&mut *lock_conn)
            .await
            .unwrap();
        assert!(locked);
        set_progress(pool, CHAT_A - 1, false, ACHIEVEMENTS_BACKFILL_FINGERPRINT).await;
        let busy = run_achievements_backfill(pool, None).await.unwrap();
        assert_eq!(busy, 0);
        let (busy_cursor, busy_done): (i64, bool) = sqlx::query_as(
            "SELECT last_chat_id, completed FROM backfill_progress WHERE task_name = $1",
        )
        .bind(ACHIEVEMENTS_BACKFILL_TASK)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!((busy_cursor, busy_done), (CHAT_A - 1, false));
        let unlocked: bool = sqlx::query_scalar("SELECT pg_advisory_unlock($1)")
            .bind(0x51A0_B070_0013_0034_i64)
            .fetch_one(&mut *lock_conn)
            .await
            .unwrap();
        assert!(unlocked);
    }

    // 8. Deleted chat encountered during run_achievements_backfill_with_hook does not stall cursor.
    sqlx::query("DELETE FROM messages WHERE chat_id = $1")
        .bind(CHAT_DEL)
        .execute(pool)
        .await
        .unwrap();
    archive::upsert_chat(
        pool,
        CHAT_DEL,
        "group",
        Some("Group Del Run"),
        None,
        false,
        true,
    )
    .await
    .unwrap();
    seed_day_messages(pool, CHAT_DEL, ALICE, 1, 1, 10).await;
    set_progress(pool, CHAT_DEL - 1, false, ACHIEVEMENTS_BACKFILL_FINGERPRINT).await;
    let p_del_run = pool.clone();
    let del_run_hit = Arc::new(AtomicBool::new(false));
    run_achievements_backfill_with_hook(pool, None, move |pt| {
        let p_del_run = p_del_run.clone();
        let del_run_hit = Arc::clone(&del_run_hit);
        async move {
            if let BackfillHookPoint::BeforePass1User { chat_id, .. } = pt
                && chat_id == CHAT_DEL
                && !del_run_hit.swap(true, Ordering::SeqCst)
            {
                sqlx::query("DELETE FROM chats WHERE chat_id = $1")
                    .bind(CHAT_DEL)
                    .execute(&p_del_run)
                    .await
                    .unwrap();
            }
            Ok(())
        }
    })
    .await
    .expect("deleted chat during run_achievements_backfill_with_hook must not stall");
    let (after_del_cursor, after_del_done): (i64, bool) = sqlx::query_as(
        "SELECT last_chat_id, completed FROM backfill_progress WHERE task_name = $1",
    )
    .bind(ACHIEVEMENTS_BACKFILL_TASK)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(after_del_cursor >= CHAT_B);
    assert!(after_del_done);

    // 9. Mid-run group -> supergroup migration behind cursor is caught up before completed = TRUE.
    archive::upsert_chat(pool, OLD_GRP, "group", Some("Old Grp"), None, false, true)
        .await
        .unwrap();
    seed_day_messages(pool, OLD_GRP, ALICE, 8, 3, 1).await;
    // Fold pre-migration daily activity (migrate_chat_id marks copied messages as migrated_history = TRUE)
    // and seed a rep_ledger row (independent of messages) before migrating.
    slovobot_pro::db::achievements::sync_user_progress_only(pool, OLD_GRP, ALICE)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO rep_ledger (chat_id, giver_id, target_id, message_id, delta, self_cost, trigger_text, created_at)
         VALUES ($1, $2, $3, 1, 1, 0, '+', NOW())",
    )
    .bind(OLD_GRP)
    .bind(ALICE)
    .bind(BOB)
    .execute(pool)
    .await
    .unwrap();
    set_progress(pool, CHAT_A - 1, false, ACHIEVEMENTS_BACKFILL_FINGERPRINT).await;
    let p_mig = pool.clone();
    let migrated = Arc::new(AtomicBool::new(false));
    let migrated_check = Arc::clone(&migrated);
    run_achievements_backfill_with_hook(pool, None, move |pt| {
        let p_mig = p_mig.clone();
        let migrated = Arc::clone(&migrated);
        async move {
            if let BackfillHookPoint::BeforeCursorSave { chat_id, .. } = pt
                && chat_id == CHAT_A
                && !migrated.swap(true, Ordering::SeqCst)
            {
                archive::migrate_chat_id(&p_mig, OLD_GRP, NEW_SGRP, 1)
                    .await
                    .unwrap();
            }
            Ok(())
        }
    })
    .await
    .expect("mid-run migration catch-up must succeed");
    assert!(migrated_check.load(Ordering::SeqCst));
    for ach_id in ["stats_regular", "rep_first_plus"] {
        let (mig_bf, mig_notified): (bool, Option<DateTime<Utc>>) = sqlx::query_as(
            "SELECT backfilled, notified_at FROM chat_achievements
             WHERE chat_id = $1 AND user_id = $2 AND achievement_id = $3 AND level = 1",
        )
        .bind(NEW_SGRP)
        .bind(ALICE)
        .bind(ach_id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert!(mig_bf, "{ach_id} in NEW_SGRP must be backfilled = TRUE");
        assert!(mig_notified.is_none(), "{ach_id} must not be notified");
    }
    assert!(is_backfill_completed(pool).await.unwrap());

    cleanup(pool).await;
}

#[cfg(feature = "fun")]
#[tokio::test]
async fn warm_fresh_anek_cache_lifecycle_and_guard_reset() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use slovobot_pro::features::jokes::{
        is_fresh_anek_prefetch_in_flight, warm_fresh_anek_cache_if_stale,
    };
    use slovobot_pro::observability::Metrics;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    /// Counts connections. Answers HTTP 500, or keeps the socket open when `hang` is set.
    async fn start_mock(hang: bool) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&hits);
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((mut socket, _)) = listener.accept().await {
                counter.fetch_add(1, Ordering::SeqCst);
                if hang {
                    held.push(socket);
                    continue;
                }
                let mut buf = [0_u8; 4096];
                let _ = socket.read(&mut buf).await;
                let _ = socket
                    .write_all(
                        b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                    )
                    .await;
                let _ = socket.shutdown().await;
            }
        });
        (base_url, hits)
    }

    /// The flag is process-wide, so a parallel test may hold it for a moment.
    async fn wait_guard_released() {
        tokio::time::timeout(Duration::from_secs(10), async {
            while is_fresh_anek_prefetch_in_flight() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("fresh prefetch guard must be released");
    }

    let Some(db) = maybe_test_db().await else {
        return;
    };
    let connection_options = db.pool().connect_options();
    // One connection, so every query sees the same temporary table.
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .after_connect(|conn, _meta| {
            Box::pin(async move {
                sqlx::query("CREATE TEMP TABLE anek_cache (LIKE anek_cache INCLUDING ALL)")
                    .execute(&mut *conn)
                    .await?;
                Ok(())
            })
        })
        .connect_with(connection_options.as_ref().clone())
        .await
        .unwrap();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let metrics = Arc::new(Metrics::default());

    // 1. An unserved fresh row means no HTTP at all.
    let (error_url, error_hits) = start_mock(false).await;
    sqlx::query(
        "INSERT INTO pg_temp.anek_cache (category, content_hash, body) \
         VALUES ('fresh', 'warm_lifecycle_1', 'Свежий анекдот для проверки прогрева')",
    )
    .execute(&pool)
    .await
    .unwrap();
    wait_guard_released().await;
    warm_fresh_anek_cache_if_stale(&pool, &http, &metrics, &error_url).await;
    assert_eq!(error_hits.load(Ordering::SeqCst), 0);
    wait_guard_released().await;

    // 2. An empty buffer triggers one request, and a 500 still releases the guard.
    sqlx::query("DELETE FROM pg_temp.anek_cache")
        .execute(&pool)
        .await
        .unwrap();
    warm_fresh_anek_cache_if_stale(&pool, &http, &metrics, &error_url).await;
    assert_eq!(error_hits.load(Ordering::SeqCst), 1);
    wait_guard_released().await;

    // 3. A hanging fetch holds the guard, a second call is a no-op, abort releases it.
    let (hang_url, hang_hits) = start_mock(true).await;
    let first = tokio::spawn({
        let (pool, http) = (pool.clone(), http.clone());
        let (metrics, url) = (Arc::clone(&metrics), hang_url.clone());
        async move { warm_fresh_anek_cache_if_stale(&pool, &http, &metrics, &url).await }
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        while hang_hits.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the first warm-up must reach the mock");
    assert!(is_fresh_anek_prefetch_in_flight());

    tokio::time::timeout(
        Duration::from_secs(2),
        warm_fresh_anek_cache_if_stale(&pool, &http, &metrics, &hang_url),
    )
    .await
    .expect("a concurrent warm-up must return immediately");
    assert_eq!(hang_hits.load(Ordering::SeqCst), 1);
    assert!(is_fresh_anek_prefetch_in_flight());

    first.abort();
    assert!(first.await.unwrap_err().is_cancelled());
    wait_guard_released().await;
    pool.close().await;
}
