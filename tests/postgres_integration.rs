use std::collections::BTreeMap;

use chrono::{Duration, Utc};
use sqlx::postgres::PgPoolOptions;

use slovobot_pro::config::{ReputationConfig, ToxicConfig};
use slovobot_pro::db::Database;
use slovobot_pro::db::anek;
use slovobot_pro::db::archive::{self, NewMessage};
use slovobot_pro::db::media_pool;
use slovobot_pro::db::nofuck::{self, ChallengeStartOutcome};
use slovobot_pro::db::quotes::{self, LinkPackOutcome, QuoteSettings};
use slovobot_pro::db::rep::{self, RepChangeOutcome, TriggerEditOp};
use slovobot_pro::db::stats::{self as db_stats, CounterIncrement};
use slovobot_pro::db::toxic::{self, PassiveToxicOutcome, ToxicNominationOutcome};
use slovobot_pro::features::stats::compute_hot_threads_24h;
use slovobot_pro::features::text::tokenize_words;

async fn maybe_test_db() -> Option<Database> {
    let url = std::env::var("DATABASE_URL").ok()?;
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect(&url)
        .await
        .expect("connect to test PostgreSQL 17");
    let db = Database::from_pool(pool);
    db.migrate().await.expect("run migrations");
    Some(db)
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

    // 2. Indefinite message archive + Forum topic guard for /🔥 + /q N & /q -N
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

    let hot = compute_hot_threads_24h(pool, chat_id, now, 10)
        .await
        .unwrap();
    assert_eq!(
        hot.len(),
        1,
        "Forum implicit topic pointer must not create fake thread"
    );
    assert_eq!(hot[0].root_message_id, 100);
    assert_eq!(hot[0].reply_count, 2);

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
            &idem_tokens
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
            &idem_tokens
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
            let (tokens, wc) = tokenize_words("компилятор телеграм цитата компилятор postgres", 4);
            let inc = CounterIncrement {
                word_count: wc,
                char_count: 50,
                emoji_count: 2,
                is_command: false,
                media_type: "text".to_owned(),
                is_reply: false,
                is_forward: false,
            };
            db_stats::record_message_analytics(&p, chat_id, uid, &inc, &tokens, now)
                .await
                .expect("concurrent analytics upsert must not deadlock");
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
    let rep_cfg = ReputationConfig::default();
    let res1 = rep::apply_reputation_change(pool, chat_id, alice, bob, 200, 5, "5", &rep_cfg, now)
        .await
        .unwrap();
    assert!(matches!(
        res1,
        RepChangeOutcome::Applied {
            giver_balance: 0,
            target_balance: 5,
            delta: 5,
            self_cost: 0,
            ..
        }
    ));

    // Immediate second vote from Alice hits progressive cooldown
    let res_cd = rep::apply_reputation_change(
        pool,
        chat_id,
        alice,
        carol,
        201,
        1,
        "+",
        &rep_cfg,
        now + Duration::seconds(10),
    )
    .await
    .unwrap();
    assert!(matches!(res_cd, RepChangeOutcome::Cooldown { .. }));

    // Bob gives -3 to Carol -> Bob pays -3 from his own balance (5 -> 2), Carol becomes -3
    let res_neg =
        rep::apply_reputation_change(pool, chat_id, bob, carol, 202, -3, "-3", &rep_cfg, now)
            .await
            .unwrap();
    assert!(matches!(
        res_neg,
        RepChangeOutcome::Applied {
            giver_balance: 2,
            target_balance: -3,
            delta: -3,
            self_cost: 3,
            ..
        }
    ));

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
    assert!(triggers.pos_words.iter().any(|w| w == "легенда"));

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
    let nf_viol = nofuck::record_violation(pool, chat_id, alice, now + Duration::seconds(3600))
        .await
        .unwrap()
        .expect("active challenge must record violation");
    assert_eq!(nf_viol.streak_secs, 3600);
    assert!(nf_viol.is_new_record);
    let active_after = nofuck::load_active_participants(pool).await.unwrap();
    assert!(!active_after.contains(&(chat_id, alice)));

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
    let vote = media_pool::vote_on_sent_media(pool, chat_id, 555, bob, 1)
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

    // Prune helper smoke check
    let _ = media_pool::prune_old_sent_media(pool, 14).await.unwrap();

    // 7b. Anek UNNEST store + O(1) LRU pop
    let stored = anek::store_jokes(
        pool,
        &[
            (
                "Интеграционный тестовый анекдот про компилятор Rust 1".to_owned(),
                Some("https://www.anekdot.ru/id/999001/".to_owned()),
            ),
            (
                "Интеграционный тестовый анекдот про PostgreSQL 19".to_owned(),
                Some("https://www.anekdot.ru/id/999002/".to_owned()),
            ),
        ],
    )
    .await
    .unwrap();
    assert!(stored <= 2);
    let popped = anek::pop_lru_joke(pool)
        .await
        .unwrap()
        .expect("anek cache must return a joke");
    assert!(!popped.body.is_empty());

    // 8. Quote settings persistence (including glass, backdrop, partial quote mode, topic badge)
    let mut qs = QuoteSettings::default_for(chat_id, 2.0);
    qs.include_reply = true;
    qs.smart_crop = true;
    qs.bubble_style = "classic".to_owned();
    qs.backdrop_style = "doodle".to_owned();
    qs.partial_quote_mode = "plain".to_owned();
    qs.show_topic_badge = false;
    quotes::upsert_settings(pool, &qs).await.unwrap();
    let loaded_qs = quotes::get_or_default_settings(pool, chat_id, 2.0)
        .await
        .unwrap();
    assert!(loaded_qs.include_reply);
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

    for i in 0..3i32 {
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
                    None
                },
                entities: None,
                media_type: "photo",
                file_id: Some(&format!("album_fid_{i}")),
                file_unique_id: Some(&format!("album_uniq_{i}")),
                media_group_id: Some("mg_test_001"),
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
    db_stats::record_message_analytics(
        pool,
        chat_id,
        carol,
        &CounterIncrement {
            media_type: "photo".to_owned(),
            ..Default::default()
        },
        &empty_tokens,
        now,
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
    )
    .await
    .unwrap();
    archive::update_member_admin_info(pool, old_group_id, alice, true, Some("главный"))
        .await
        .unwrap();
    rep::toggle_rating_switch(pool, old_group_id).await.unwrap(); // rating_enabled -> false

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

    // Perform atomic group -> supergroup migration
    assert!(
        archive::migrate_chat_id(pool, old_group_id, new_supergroup_id)
            .await
            .unwrap()
    );
    // Second call (e.g. migrate_from_chat_id after migrate_to_chat_id) must be an idempotent no-op
    assert!(
        !archive::migrate_chat_id(pool, old_group_id, new_supergroup_id)
            .await
            .unwrap()
    );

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
    // Chat settings & chat_members FK survived migration
    assert!(
        !rep::is_rating_enabled(pool, new_supergroup_id)
            .await
            .unwrap()
    );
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
}
