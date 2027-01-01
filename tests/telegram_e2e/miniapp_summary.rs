#[allow(unused_imports)]
use crate::*;

#[cfg(feature = "miniapp")]
#[tokio::test]
async fn v1_6_miniapp_quiz_stats_auth_and_summary() {
    use slovobot_pro::webapp::auth::{LaunchTab, encode_startapp_token, hmac_sha256};
    use slovobot_pro::webapp::build_router;
    use slovobot_pro::webapp::middleware::WebAppRuntime;

    const GROUP: i64 = -1008880960;
    const GOLD_ONLY_GROUP: i64 = -1008880961;
    const U1: i64 = 880961;
    const U2: i64 = 880962;
    const U3: i64 = 880963;
    const U4: i64 = 880964;
    const OUTSIDER: i64 = 880969;

    let Some(mut ctx) =
        TestContext::new(&[GROUP, GOLD_ONLY_GROUP], &[U1, U2, U3, U4, OUTSIDER]).await
    else {
        return;
    };
    ctx.enable_all_modules(&[GROUP, GOLD_ONLY_GROUP]).await;
    Arc::make_mut(&mut ctx.state.cfg).telegram.token = "123456:E2E_TEST_TOKEN".to_owned();
    Arc::make_mut(&mut ctx.state.cfg).webapp.enabled = true;
    Arc::make_mut(&mut ctx.state.cfg).webapp.short_name = "app".to_owned();
    Arc::make_mut(&mut ctx.state.cfg).webapp.secret = Some("e2e-miniapp-secret".to_owned());

    // Seed 4 active users and 8 quality messages in GROUP
    let sample_msgs = [
        (
            101,
            U1,
            "Я вообще зашел на пять минут посмотреть, а остался до ночи",
        ),
        (
            102,
            U2,
            "Деплой в пятницу вечером это отдельная форма экстремального спорта",
        ),
        (
            103,
            U3,
            "Если тест упал один раз, просто запусти его еще раз и не смотри",
        ),
        (
            104,
            U4,
            "Настоящий архитектор всегда рисует сначала квадратики, потом стрелочки",
        ),
        (
            105,
            U1,
            "База данных никогда не врет, врут только наши кэши в памяти",
        ),
        (
            106,
            U2,
            "Кофе закончился ровно в момент когда продакшн начал греться",
        ),
        (
            107,
            U3,
            "Оптимизация без профилирования это просто гадание на кофейной гуще",
        ),
        (
            108,
            U4,
            "Лучший багфикс это тот, который удаляет триста строк старого кода",
        ),
    ];
    for (mid, uid, text) in sample_msgs {
        ctx.send(message(GROUP, mid, uid, text)).await;
    }

    // 1. Test /app command emits Direct Link with signed startapp token, and /quiz_off toggles opt-out
    ctx.mock.take_requests();
    ctx.send(message(GROUP, 120, U1, "/app")).await;
    let app_msg = only_request(&ctx.mock, "sendMessage");
    let btn_url = app_msg.fields["reply_markup"]["inline_keyboard"][0][0]["url"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        btn_url.contains("t.me/e2etestbot/app?startapp=h_m1008880960_"),
        "{btn_url}"
    );

    ctx.mock.take_requests();
    ctx.send(message(GROUP, 121, OUTSIDER, "/quiz_off")).await;
    let opt_text = only_request(&ctx.mock, "sendMessage").fields["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(opt_text.contains("исключены"), "{opt_text}");

    // Isolate the global joke buffer from concurrently running Telegram command tests.
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .after_connect(|conn, _| {
            Box::pin(async move {
                sqlx::query("CREATE TEMP TABLE anek_cache (LIKE anek_cache INCLUDING ALL)")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect_with(ctx.pool().connect_options().as_ref().clone())
        .await
        .unwrap();
    ctx.state.db = Database::from_pool(pool);
    let cooldowns = &mut Arc::make_mut(&mut ctx.state.cfg).cooldowns;
    cooldowns.user_secs = 0;
    cooldowns.global_secs = 0;

    // 2. Start real Axum Mini App router on ephemeral local port
    let bot_token = ctx.state.cfg.telegram.token.clone();
    let secret = ctx.state.cfg.webapp.effective_secret(&bot_token);
    let rt = Arc::new(WebAppRuntime::new(
        ctx.bot.clone(),
        ctx.state.clone(),
        bot_token.clone(),
        secret.clone(),
    ));
    let app = build_router(rt);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let sign_init_data = |uid: i64, name: &str| -> String {
        let now = chrono::Utc::now().timestamp().to_string();
        let user_json = format!(r#"{{"id":{uid},"first_name":"{name}"}}"#);
        let pairs = [("auth_date", now.as_str()), ("user", user_json.as_str())];
        let dcs = format!("auth_date={}\nuser={}", now, user_json);
        let sk = hmac_sha256(b"WebAppData", bot_token.as_bytes());
        let hash = hex::encode(hmac_sha256(&sk, dcs.as_bytes()));
        let mut ser = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in pairs {
            ser.append_pair(k, v);
        }
        ser.append_pair("hash", &hash);
        ser.finish()
    };

    let startapp = encode_startapp_token(&secret, GROUP, LaunchTab::Hub);

    // 2a. Missing auth -> 401
    let r401 = client
        .get(format!("{base}/api/v1/bootstrap?startapp={startapp}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r401.status(), 401);
    assert!(r401.headers().contains_key("content-security-policy"));

    // 2b. Valid initData for outsider (left chat) -> 403 fail-closed
    ctx.mock
        .set_response("getChatMember", member(OUTSIDER, "left"));
    let r403 = client
        .get(format!("{base}/api/v1/bootstrap?startapp={startapp}"))
        .header(
            "Authorization",
            format!("tma {}", sign_init_data(OUTSIDER, "Out")),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(r403.status(), 403);

    // 2c. Valid initData for U1 (member) -> 200 bootstrap
    ctx.mock.set_response("getChatMember", member(U1, "member"));
    let auth_u1 = format!("tma {}", sign_init_data(U1, "Alice"));
    let boot: Value = client
        .get(format!("{base}/api/v1/bootstrap?startapp={startapp}"))
        .header("Authorization", &auth_u1)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(boot["chat_id"], GROUP);
    assert_eq!(boot["tab"], "hub");

    // Mini App REST: daily games state and reg toggle.
    let games_path = format!("/api/v1/chats/{GROUP}/games");
    let reg_path = format!("/api/v1/chats/{GROUP}/games/reg");

    let daily0: Value = client
        .get(format!("{base}{games_path}"))
        .header("Authorization", &auth_u1)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(daily0["daily_enabled"], true);
    assert_eq!(daily0["daily_pool_mode"], "reg");
    assert_eq!(daily0["daily_registered"], false);
    assert_eq!(daily0["daily_opted_out"], false);
    assert_eq!(daily0["daily_participants_count"], 0);

    let reg1: Value = client
        .post(format!("{base}{reg_path}"))
        .header("Authorization", &auth_u1)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reg1["daily_registered"], true);
    assert_eq!(reg1["daily_opted_out"], false);
    assert_eq!(reg1["daily_participants_count"], 1);

    let reg2: Value = client
        .post(format!("{base}{reg_path}"))
        .header("Authorization", &auth_u1)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reg2["daily_registered"], false);
    assert_eq!(reg2["daily_opted_out"], true);
    assert_eq!(reg2["daily_participants_count"], 0);

    let daily2: Value = client
        .get(format!("{base}{games_path}"))
        .header("Authorization", &auth_u1)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(daily2["daily_registered"], false);
    assert_eq!(daily2["daily_opted_out"], true);
    assert_eq!(daily2["daily_participants_count"], 0);

    let reg3: Value = client
        .post(format!("{base}{reg_path}"))
        .header("Authorization", &auth_u1)
        .json(&json!({ "registered": true, "confirm_rejoin": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reg3["daily_registered"], true);
    assert_eq!(reg3["daily_opted_out"], false);
    assert_eq!(reg3["daily_participants_count"], 1);

    // Duplicate POST with an explicit registered: true must stay idempotent.
    let reg4: Value = client
        .post(format!("{base}{reg_path}"))
        .header("Authorization", &auth_u1)
        .json(&json!({ "registered": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reg4["daily_registered"], true);
    assert_eq!(reg4["daily_opted_out"], false);
    assert_eq!(reg4["daily_participants_count"], 1);

    let publish = || {
        client
            .post(format!("{base}/api/v1/chats/{GROUP}/publish"))
            .header("Authorization", &auth_u1)
            .json(&json!({ "action": "anek" }))
            .send()
    };
    use slovobot_pro::db::anek::store_jokes;
    store_jokes(ctx.pool(), "old", &[("Архив".to_owned(), None)])
        .await
        .unwrap();
    ctx.mock.take_requests();
    assert_eq!(publish().await.unwrap().status(), 404);
    assert!(ctx.mock.requests("sendMessage").is_empty());

    store_jokes(ctx.pool(), "random", &[("Раз < два".to_owned(), None)])
        .await
        .unwrap();
    assert_eq!(publish().await.unwrap().status(), 200);
    let joke_msg = only_request(&ctx.mock, "sendMessage");
    assert_eq!(joke_msg.fields["chat_id"], GROUP);
    assert_eq!(
        joke_msg.fields["text"],
        "😂 Раз &lt; два\n\n<i>По запросу Alice</i>"
    );
    let served: i32 =
        sqlx::query_scalar("SELECT serve_count FROM anek_cache WHERE category = 'random'")
            .fetch_one(ctx.pool())
            .await
            .unwrap();
    assert_eq!(served, 1);

    // A broken cache isn't an empty cache. Change only the connection-local table.
    sqlx::query("ALTER TABLE pg_temp.anek_cache RENAME COLUMN body TO unavailable")
        .execute(ctx.pool())
        .await
        .unwrap();
    ctx.mock.take_requests();
    assert_eq!(publish().await.unwrap().status(), 500);
    assert!(ctx.mock.requests("sendMessage").is_empty());

    // 3. Full 5-question Daily Quiz lifecycle + PNG card + 50/50 hint + leaderboard
    let mut sess: Value = client
        .post(format!("{base}/api/v1/quiz/start"))
        .header("Authorization", &auth_u1)
        .json(&json!({ "chat_id": GROUP, "mode": "daily" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sess["finished"], false);
    assert_eq!(sess["total_questions"], 5);
    let sid = sess["session_id"].as_i64().unwrap();
    let card_url = sess["card_url"].as_str().unwrap().to_owned();

    // Render masked QuotLy PNG card
    let card_bytes = client
        .get(format!("{base}{card_url}"))
        .header("Authorization", &auth_u1)
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert!(
        card_bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "card must be valid PNG"
    );

    // 50/50 hint eliminates exactly 2 wrong options (idempotent with question_index)
    let hint: Value = client
        .post(format!("{base}/api/v1/quiz/hint"))
        .header("Authorization", &auth_u1)
        .json(&json!({ "session_id": sid, "question_index": 0 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hint["eliminated_option_ids"].as_array().unwrap().len(), 2);

    // Stale question_index on answer is rejected with 409 Conflict
    let r409 = client
        .post(format!("{base}/api/v1/quiz/answer"))
        .header("Authorization", &auth_u1)
        .json(&json!({ "session_id": sid, "question_index": 2, "option_id": "opt_0" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r409.status(), 409);

    // Answer all 5 questions
    for step in 0..5 {
        let ans: Value = client
            .post(format!("{base}/api/v1/quiz/answer"))
            .header("Authorization", &auth_u1)
            .json(&json!({ "session_id": sid, "question_index": step, "option_id": "opt_0" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(ans["author_name"].as_str().is_some());
        if step < 4 {
            assert_eq!(ans["finished"], false);
            sess = ans["next_question"].clone();
            assert!(sess["card_url"].as_str().is_some());
        } else {
            assert_eq!(ans["finished"], true);
            assert_eq!(ans["result_grid"].as_str().unwrap().chars().count(), 5);
        }
    }

    // Leaderboard includes U1 with streak >= 1
    let lb: Value = client
        .get(format!(
            "{base}/api/v1/quiz/leaderboard?chat_id={GROUP}&period=day"
        ))
        .header("Authorization", &auth_u1)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(lb["my_streak"], 1);
    assert_eq!(lb["rows"].as_array().unwrap().len(), 1);

    // 4. Stats / Wrapped + Heatmap + Personal PNG card
    let ov: Value = client
        .get(format!(
            "{base}/api/v1/stats/overview?chat_id={GROUP}&period=all"
        ))
        .header("Authorization", &auth_u1)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(ov["summary"]["total_messages"].as_i64().unwrap() >= 8);

    let hm: Value = client
        .get(format!("{base}/api/v1/stats/heatmap?chat_id={GROUP}"))
        .header("Authorization", &auth_u1)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hm["grid"].as_array().unwrap().len(), 7);

    let me_card = client
        .get(format!("{base}/api/v1/stats/me/card?chat_id={GROUP}"))
        .header("Authorization", &auth_u1)
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert!(
        me_card.starts_with(b"\x89PNG\r\n\x1a\n"),
        "personal stat card must be valid PNG"
    );

    // 5. Gold Pool works even when archive_texts = FALSE
    for (mid, uid, text) in &sample_msgs[..5] {
        ctx.send(message(GOLD_ONLY_GROUP, *mid, *uid, text)).await;
    }
    let pack = slovobot_pro::db::quotes::create_pack_record(
        ctx.pool(),
        GOLD_ONLY_GROUP,
        1,
        U1,
        "gold_only_pack_by_e2etestbot",
        "Золотой фонд",
        5,
    )
    .await
    .unwrap();
    for (i, (mid, _, _)) in sample_msgs[..5].iter().enumerate() {
        sqlx::query(
            "INSERT INTO sticker_pack_items (pack_id, sticker_file_id, sticker_file_unique_id, source_chat_id, source_message_id, added_by_user_id) VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(pack.id)
        .bind(format!("gold_fid_{i}"))
        .bind(format!("gold_uid_{i}"))
        .bind(GOLD_ONLY_GROUP)
        .bind(*mid)
        .bind(U1)
        .execute(ctx.pool())
        .await
        .unwrap();
    }
    sqlx::query("UPDATE chats SET archive_texts = FALSE WHERE chat_id = $1")
        .bind(GOLD_ONLY_GROUP)
        .execute(ctx.pool())
        .await
        .unwrap();

    let gold_resp = client
        .post(format!("{base}/api/v1/quiz/start"))
        .header("Authorization", &auth_u1)
        .json(&json!({ "chat_id": GOLD_ONLY_GROUP, "mode": "daily" }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        gold_resp.status(),
        200,
        "Gold Pool stickerpack quotes must work even when archive_texts = FALSE"
    );

    // 6. Quiet evening summary tick fires at 21:00 only when >= 3 players finished today
    let today: chrono::NaiveDate =
        sqlx::query_scalar("SELECT (NOW() AT TIME ZONE 'Europe/Moscow')::DATE")
            .fetch_one(ctx.pool())
            .await
            .unwrap();
    for (uid, sc) in [(U2, 420), (U3, 350)] {
        sqlx::query(
            "INSERT INTO quote_game_daily_scores (chat_id, user_id, round_date, score, correct_count, total_count, result_grid, duration_ms)
             VALUES ($1, $2, $3, $4, 4, 5, '🟩🟩🟩🟩🟥', 12000) ON CONFLICT DO NOTHING",
        )
        .bind(GROUP)
        .bind(uid)
        .bind(today)
        .bind(sc)
        .execute(ctx.pool())
        .await
        .unwrap();
    }
    ctx.mock.take_requests();
    let evening_utc = today.and_hms_opt(18, 5, 0).unwrap().and_utc(); // 21:05 Europe/Moscow
    let score_cnt: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM quote_game_daily_scores WHERE chat_id = $1 AND round_date = $2",
    )
    .bind(GROUP)
    .bind(today)
    .fetch_one(ctx.pool())
    .await
    .unwrap();
    let tick_sent = slovobot_pro::bot::schedulers::run_daily_quiz_summary_tick(
        &ctx.bot,
        &ctx.state,
        evening_utc,
    )
    .await
    .unwrap();
    assert_eq!(score_cnt, 3, "expected 3 daily scores for {today}");
    assert_eq!(tick_sent, 1, "expected summary tick to send 1 message");
    let sent_summaries: Vec<_> = ctx
        .mock
        .requests("sendMessage")
        .into_iter()
        .filter(|r| r.fields["chat_id"] == GROUP)
        .collect();
    assert_eq!(sent_summaries.len(), 1);
    assert!(
        sent_summaries[0].fields["text"]
            .as_str()
            .unwrap()
            .contains("Итоги «Цитаты дня»")
    );

    use slovobot_pro::features::ai_summary::{load_latest_daily_summary, save_daily_summary};
    for chat_id in [GROUP, GOLD_ONLY_GROUP] {
        save_daily_summary(ctx.pool(), chat_id, today, "Сводка группы")
            .await
            .unwrap();
    }
    let saved = load_latest_daily_summary(ctx.pool(), GROUP)
        .await
        .unwrap()
        .unwrap();
    let share_id = slovobot_pro::bot::telegram::create_shareable_snapshot(
        &ctx.state,
        ChatId(GROUP),
        U2 as u64,
        "Bob",
        "Выпуск",
        Some(&saved),
    );
    let erased = client
        .post(format!("{base}/api/v1/chats/{GROUP}/privacy/forget-me"))
        .header("Authorization", &auth_u1)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(erased["redacted"].as_u64().unwrap() > 0);
    assert!(
        load_latest_daily_summary(ctx.pool(), GROUP)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        load_latest_daily_summary(ctx.pool(), GOLD_ONLY_GROUP)
            .await
            .unwrap()
            .is_some()
    );
    save_daily_summary(ctx.pool(), GROUP, today, "Новый выпуск")
        .await
        .unwrap();
    ctx.mock.take_requests();
    ctx.callback(
        "share_erased",
        U2,
        &format!("sh:{share_id}"),
        message(GROUP, 250, BOT_ID, "Выпуск"),
    )
    .await;
    assert!(ctx.mock.requests("sendMessage").is_empty());
    assert_eq!(
        only_request(&ctx.mock, "answerCallbackQuery").fields["show_alert"],
        true
    );

    let repeated: Value = client
        .post(format!("{base}/api/v1/chats/{GROUP}/privacy/forget-me"))
        .header("Authorization", &auth_u1)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(repeated["redacted"], 0);
    assert_eq!(
        load_latest_daily_summary(ctx.pool(), GROUP)
            .await
            .unwrap()
            .unwrap()
            .html,
        "Новый выпуск"
    );
    let resumed: Value = client
        .post(format!("{base}/api/v1/quiz/start"))
        .header("Authorization", &auth_u1)
        .json(&json!({ "chat_id": GROUP, "mode": "daily" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resumed["finished"], true);
    assert_eq!(resumed["session_id"], sid);

    server_handle.abort();
}

#[tokio::test]
#[cfg(all(
    feature = "miniapp",
    feature = "reputation",
    feature = "challenges",
    feature = "fun"
))]
async fn v1_7_tag_votes_taboo_inline_and_webhook() {
    use slovobot_pro::bot::inline::handle_inline_query;
    use slovobot_pro::bot::taboo::run_taboo_rounds_expiry_tick;
    use slovobot_pro::bot::tag_votes::run_tag_votes_expiry_tick;
    use slovobot_pro::webapp::auth::hmac_sha256;
    use slovobot_pro::webapp::build_router_with_webhook;
    use slovobot_pro::webapp::middleware::WebAppRuntime;

    const GROUP: i64 = -100_971_700_001;
    const ADMIN: i64 = 71_701;
    const BOB: i64 = 71_702;
    const CHARLIE: i64 = 71_703;
    const DAVE: i64 = 71_704;

    let Some(mut ctx) = TestContext::new(&[GROUP], &[ADMIN, BOB, CHARLIE, DAVE]).await else {
        return;
    };
    ctx.enable_all_modules(&[GROUP]).await;
    Arc::make_mut(&mut ctx.state.cfg).telegram.token = "123456:E2E_V17_TOKEN".to_owned();
    Arc::make_mut(&mut ctx.state.cfg).webapp.enabled = true;
    Arc::make_mut(&mut ctx.state.cfg).webapp.public_url =
        Some("https://slovobot.example.test".to_owned());

    // Seed group chat & users.
    ctx.send(message(GROUP, 1, ADMIN, "привет чат")).await;
    ctx.send(message(GROUP, 2, BOB, "кринж и дебил")).await;
    ctx.send(message(GROUP, 3, CHARLIE, "имба")).await;
    ctx.send(message(GROUP, 4, DAVE, "база")).await;

    // 1. #40 Tag vote lifecycle: /tag -> ballots -> expiry -> setChatMemberTag.
    ctx.mock.set_response(
        "getChatMember",
        json!({
            "status": "administrator",
            "user": user(BOT_ID),
            "can_manage_tags": true
        }),
    );
    ctx.mock.set_response("setChatMemberTag", json!(true));
    // Note: telegram_mock returns the same getChatMember stub unless overridden per user,
    // so verify validate_tag_text + DB vote lifecycle + expiry tick with a regular member response.
    ctx.mock.set_response(
        "getChatMember",
        json!({
            "status": "member",
            "user": user(BOB),
            "can_manage_tags": true
        }),
    );
    ctx.mock.take_requests();
    ctx.mock
        .set_response("sendMessage", message(GROUP, 50, BOT_ID, "poll"));
    ctx.send(reply(
        message(GROUP, 10, ADMIN, "/tag Хранитель мемов"),
        message(GROUP, 2, BOB, "кринж и дебил"),
    ))
    .await;
    let poll_req = only_request(&ctx.mock, "sendMessage");
    assert!(
        poll_req.fields["text"]
            .as_str()
            .unwrap()
            .contains("Хранитель мемов")
    );

    let vote_id: i64 =
        sqlx::query_scalar("SELECT id FROM tag_votes WHERE chat_id = $1 AND status = 'open'")
            .bind(GROUP)
            .fetch_one(ctx.pool())
            .await
            .unwrap();

    // 3 Yes votes (meeting default quorum = 3).
    for (idx, uid) in [ADMIN, CHARLIE, DAVE].into_iter().enumerate() {
        ctx.callback(
            &format!("tag_yes_{idx}"),
            uid,
            &format!("tagv:{vote_id}:yes"),
            message(GROUP, 50, BOT_ID, "poll"),
        )
        .await;
    }

    // Expire vote and run tick -> must call setChatMemberTag once and mark 'applied'.
    ctx.mock.take_requests();
    let future = chrono::Utc::now() + chrono::Duration::minutes(30);
    let resolved = run_tag_votes_expiry_tick(&ctx.bot, &ctx.state, future)
        .await
        .unwrap();
    assert_eq!(resolved, 1);
    let set_reqs = ctx.mock.requests("setChatMemberTag");
    assert_eq!(set_reqs.len(), 1);
    assert_eq!(set_reqs[0].fields["tag"], "Хранитель мемов");

    // Re-running tick is idempotent (0 calls).
    ctx.mock.take_requests();
    let resolved_again = run_tag_votes_expiry_tick(&ctx.bot, &ctx.state, future)
        .await
        .unwrap();
    assert_eq!(resolved_again, 0);
    assert!(ctx.mock.requests("setChatMemberTag").is_empty());

    // 2. #14 /words_top + /taboo custom words (including Russian stopwords!).
    ctx.mock.take_requests();
    ctx.send(message(GROUP, 20, ADMIN, "/words_top slang 7d"))
        .await;
    let wt_req = only_request(&ctx.mock, "sendMessage");
    assert!(wt_req.fields["text"].as_str().unwrap().contains("Сленг"));

    ctx.mock.take_requests();
    ctx.mock
        .set_response("sendMessage", message(GROUP, 60, BOT_ID, "taboo"));
    ctx.send(message(
        GROUP,
        21,
        ADMIN,
        "/taboo 1h спасибо, ладно, короче",
    ))
    .await;
    let round_id: i64 =
        sqlx::query_scalar("SELECT id FROM taboo_rounds WHERE chat_id = $1 AND status = 'active'")
            .bind(GROUP)
            .fetch_one(ctx.pool())
            .await
            .unwrap();

    // BOB joins; ADMIN says «короче» -> breaks ADMIN's streak, BOB stays clean.
    ctx.callback(
        "taboo_join",
        BOB,
        &format!("taboo:{round_id}:join"),
        message(GROUP, 60, BOT_ID, "taboo"),
    )
    .await;
    ctx.mock.take_requests();
    ctx.send(message(GROUP, 22, ADMIN, "короче, всем пока"))
        .await;
    let break_msgs = ctx.mock.requests("sendMessage");
    assert!(break_msgs.iter().any(|r| {
        r.fields["text"]
            .as_str()
            .unwrap_or("")
            .contains("Табу нарушено")
    }));

    // Expire round -> BOB wins, ADMIN is in fallen list.
    ctx.mock.take_requests();
    let done = run_taboo_rounds_expiry_tick(
        &ctx.bot,
        &ctx.state,
        chrono::Utc::now() + chrono::Duration::hours(2),
    )
    .await
    .unwrap();
    assert_eq!(done, 1);

    // 3. Inline query handler (`q <text>`).
    ctx.mock.take_requests();
    ctx.mock.set_response("answerInlineQuery", json!(true));
    let iq: teloxide::types::InlineQuery = serde_json::from_value(json!({
        "id": "iq_1",
        "from": user(ADMIN),
        "query": "q Привет из инлайна",
        "offset": ""
    }))
    .unwrap();
    handle_inline_query(ctx.bot.clone(), iq, ctx.state.clone())
        .await
        .unwrap();
    let iq_reqs = ctx.mock.requests("answerInlineQuery");
    assert_eq!(iq_reqs.len(), 1);

    // 4. Webhook secret validation (403 on wrong secret, 200 on valid secret) + Mini App categories API.
    let (wh_tx, mut wh_rx) = tokio::sync::mpsc::channel(8);
    ctx.state.metrics.set_ready(true);
    let rt = Arc::new(WebAppRuntime::new(
        ctx.bot.clone(),
        ctx.state.clone(),
        ctx.state.cfg.telegram.token.clone(),
        ctx.state
            .cfg
            .webapp
            .effective_secret(&ctx.state.cfg.telegram.token),
    ));
    let app = build_router_with_webhook(rt, Some(("super_secret_v17".to_owned(), wh_tx)));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = reqwest::Client::new();
    let sample_update = json!({
        "update_id": 999_001,
        "message": message(GROUP, 77, ADMIN, "webhook ping")
    });
    let r_bad = client
        .post(format!("http://{addr}/telegram/webhook"))
        .header("X-Telegram-Bot-Api-Secret-Token", "wrong_token")
        .json(&sample_update)
        .send()
        .await
        .unwrap();
    assert_eq!(r_bad.status(), 403);

    let r_ok = client
        .post(format!("http://{addr}/telegram/webhook"))
        .header("X-Telegram-Bot-Api-Secret-Token", "super_secret_v17")
        .json(&sample_update)
        .send()
        .await
        .unwrap();
    assert_eq!(r_ok.status(), 200);
    assert!(wh_rx.try_recv().is_ok());

    // The dispatcher may still be busy with an earlier update, with the channel open.
    ctx.state.metrics.mark_shutting_down();
    let mut next = sample_update.clone();
    next["update_id"] = json!(999_002);
    for (update, expected) in [(&sample_update, 200), (&next, 503)] {
        let response = client
            .post(format!("http://{addr}/telegram/webhook"))
            .header("X-Telegram-Bot-Api-Secret-Token", "super_secret_v17")
            .json(update)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
    assert!(wh_rx.is_empty());

    let bot_token = ctx.state.cfg.telegram.token.clone();
    let now_s = chrono::Utc::now().timestamp().to_string();
    let user_json = format!(r#"{{"id":{ADMIN},"first_name":"Admin"}}"#);
    let dcs = format!("auth_date={now_s}\nuser={user_json}");
    let sk = hmac_sha256(b"WebAppData", bot_token.as_bytes());
    let hash = hex::encode(hmac_sha256(&sk, dcs.as_bytes()));
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    ser.append_pair("auth_date", &now_s);
    ser.append_pair("user", &user_json);
    ser.append_pair("hash", &hash);
    let init_data = ser.finish();
    let r_cat = client
        .get(format!(
            "http://{addr}/api/v1/stats/categories?chat_id={GROUP}&category=slang&period=7d"
        ))
        .header("Authorization", format!("tma {init_data}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r_cat.status(), 200);
    let cat_json: Value = r_cat.json().await.unwrap();
    assert_eq!(cat_json["category"], "slang");

    srv.abort();
}

#[tokio::test]
async fn summary_ephemeral_fallback_and_silent_regeneration_e2e() {
    use chrono::{NaiveDate, TimeZone};
    use slovobot_pro::bot::schedulers::regenerate_daily_summaries_silent;
    use slovobot_pro::features::ai_summary::{load_latest_daily_summary, save_daily_summary};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const GROUP: i64 = -1_009_932_001;
    const USER: i64 = 993_2001;
    let Some(ctx) = TestContext::new(&[GROUP], &[USER]).await else {
        return;
    };
    ctx.enable_all_modules(&[GROUP]).await;
    sqlx::query(
        "UPDATE chats SET daily_summary_enabled = TRUE, archive_texts = TRUE WHERE chat_id = $1",
    )
    .bind(GROUP)
    .execute(ctx.state.db.pool())
    .await
    .unwrap();
    slovobot_pro::db::archive::upsert_user(
        ctx.state.db.pool(),
        USER,
        Some("tester"),
        "Тестер",
        None,
        false,
    )
    .await
    .unwrap();

    let target_date = NaiveDate::from_ymd_opt(2026, 12, 19).unwrap();
    save_daily_summary(
        ctx.state.db.pool(),
        GROUP,
        target_date,
        "🌙 <b>Итоги дня</b>\n\nСтарый снимок",
    )
    .await
    .unwrap();

    // 1. `/summary` on a past date when Telegram returns `BOT_NOT_ADMIN`:
    //    first shows the 2-button gate publicly, then clicking `sum:show` delivers the summary publicly (no share button).
    let show_old = format!("sum:show:{USER}:20261219");
    let hide_old = format!("sum:hide:{USER}");
    ctx.mock.take_requests();
    ctx.mock
        .enqueue_error("sendMessage", 400, "Bad Request: BOT_NOT_ADMIN");
    ctx.send(message(GROUP, 10, USER, "/summary")).await;
    ctx.drain_commands().await;
    ctx.state.outbound.drain().await;
    let msgs = ctx.mock.requests("sendMessage");
    assert_eq!(
        msgs.len(),
        2,
        "BOT_NOT_ADMIN on ephemeral gate must trigger public fallback"
    );
    assert!(
        msgs[0].fields.get("ephemeral_message_parameters").is_some(),
        "first gate attempt must be ephemeral"
    );
    assert!(
        msgs[1].fields.get("ephemeral_message_parameters").is_none(),
        "gate fallback must be public sendMessage"
    );
    let gate_text = msgs[1].fields["text"].as_str().unwrap_or("");
    assert!(!gate_text.contains("Старый снимок"), "{gate_text}");
    let gate_markup = msgs[1]
        .fields
        .get("reply_markup")
        .map(Value::to_string)
        .unwrap_or_default();
    assert!(gate_markup.contains(&show_old), "{gate_markup}");
    assert!(gate_markup.contains(&hide_old), "{gate_markup}");
    assert!(!gate_markup.contains("sh:"), "{gate_markup}");

    let gate_panel = json!({
        "message_id": 9001,
        "date": 1_798_750_000,
        "chat": {"id": GROUP, "type": "supergroup", "title": "Summary E2E"},
        "from": user(BOT_ID),
        "text": gate_text
    });
    ctx.mock.take_requests();
    ctx.mock
        .enqueue_error("sendMessage", 400, "Bad Request: BOT_NOT_ADMIN");
    ctx.callback("sum_old_show", USER, &show_old, gate_panel)
        .await;
    let show_msgs = ctx.mock.requests("sendMessage");
    assert_eq!(
        show_msgs.len(),
        2,
        "BOT_NOT_ADMIN on summary reveal must fall back publicly"
    );
    assert!(
        show_msgs[0]
            .fields
            .get("ephemeral_message_parameters")
            .is_some()
    );
    assert!(
        show_msgs[1]
            .fields
            .get("ephemeral_message_parameters")
            .is_none()
    );
    assert!(
        show_msgs[1].fields["text"]
            .as_str()
            .unwrap_or("")
            .contains("Старый снимок")
    );
    let fallback_markup = show_msgs[1]
        .fields
        .get("reply_markup")
        .map(Value::to_string)
        .unwrap_or_default();
    assert!(
        !fallback_markup.contains("Показать в чат") && !fallback_markup.contains("sh:"),
        "public fallback must not attach share button, got: {fallback_markup}"
    );

    // 2. `/summary` when Telegram returns transient 500 -> must NOT fall back publicly.
    ctx.mock.take_requests();
    ctx.mock
        .enqueue_error("sendMessage", 500, "Internal Server Error");
    ctx.send(message(GROUP, 11, USER, "/summary")).await;
    ctx.drain_commands().await;
    ctx.state.outbound.drain().await;
    let err_msgs = ctx.mock.requests("sendMessage");
    assert_eq!(
        err_msgs.len(),
        1,
        "transient 500 must not leak a duplicate public message"
    );

    // 3. Silent historical regeneration for 2026-12-19: must strictly include only 2026-12-19 MSK
    // messages and exclude 2026-12-20 MSK messages, without touching Telegram API.
    let msk_day_msg = Utc.with_ymd_and_hms(2026, 12, 19, 12, 0, 0).unwrap();
    let msk_next_day_msg = Utc.with_ymd_and_hms(2026, 12, 19, 22, 0, 0).unwrap(); // 2026-12-20 01:00 MSK
    for i in 1..=16i32 {
        let text = if i == 1 {
            "Релиз пойдет ровно после всех тестов".to_owned()
        } else {
            format!("Сообщение номер {i} про обсуждение архитектуры и миграций")
        };
        sqlx::query(
            "INSERT INTO messages (chat_id, message_id, user_id, text, media_type, analytics_counted, created_at)
             VALUES ($1, $2, $3, $4, 'text', TRUE, $5)",
        )
        .bind(GROUP)
        .bind(100 + i)
        .bind(USER)
        .bind(text)
        .bind(msk_day_msg + chrono::Duration::minutes(i64::from(i)))
        .execute(ctx.state.db.pool())
        .await
        .unwrap();
    }
    for i in 1..=4i32 {
        sqlx::query(
            "INSERT INTO messages (chat_id, message_id, user_id, text, media_type, analytics_counted, created_at)
             VALUES ($1, $2, $3, $4, 'text', TRUE, $5)",
        )
        .bind(GROUP)
        .bind(200 + i)
        .bind(USER)
        .bind(format!("NEXT_DAY_SHOULD_NOT_APPEAR_{i}"))
        .bind(msk_next_day_msg + chrono::Duration::minutes(i64::from(i)))
        .execute(ctx.state.db.pool())
        .await
        .unwrap();
    }

    // Start local mock OpenAI-compatible server capturing the exact request body.
    let llm_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let llm_port = llm_listener.local_addr().unwrap().port();
    let captured_body = Arc::new(std::sync::Mutex::new(String::new()));
    let captured_body_c = Arc::clone(&captured_body);
    let llm_srv = tokio::spawn(async move {
        if let Ok((mut stream, _)) = llm_listener.accept().await {
            let mut buf = vec![0u8; 65_536];
            let mut full = Vec::new();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            let mut content_len: Option<usize> = None;
            let mut header_end: Option<usize> = None;
            while tokio::time::Instant::now() < deadline {
                let Ok(Ok(n)) =
                    tokio::time::timeout(Duration::from_millis(500), stream.read(&mut buf)).await
                else {
                    break;
                };
                if n == 0 {
                    break;
                }
                full.extend_from_slice(&buf[..n]);
                if header_end.is_none()
                    && let Some(pos) = full.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    header_end = Some(pos + 4);
                    let hdr = String::from_utf8_lossy(&full[..pos]);
                    for line in hdr.lines() {
                        if let Some((k, v)) = line.split_once(':')
                            && k.trim().eq_ignore_ascii_case("content-length")
                        {
                            content_len = v.trim().parse::<usize>().ok();
                        }
                    }
                }
                if let (Some(he), Some(cl)) = (header_end, content_len)
                    && full.len() >= he + cl
                {
                    break;
                }
            }
            if let Some(he) = header_end {
                *captured_body_c.lock().unwrap() =
                    String::from_utf8_lossy(&full[he..]).into_owned();
            }
            let summary_json = json!({
                "day_type": "normal",
                "topics": [{
                    "title": "Подготовка релиза",
                    "text": "В чате разобрали архитектуру и договорились проверить все тесты до выкладки.",
                    "anchor_id": 1,
                    "evidence_ids": [1, 2]
                }],
                "quote": {
                    "message_id": 1,
                    "text": "Релиз пойдет ровно после всех тестов"
                }
            })
            .to_string();
            let resp_body = json!({
                "choices": [{
                    "finish_reason": "stop",
                    "message": { "role": "assistant", "content": summary_json }
                }],
                "usage": { "prompt_tokens": 320, "completion_tokens": 90 }
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_body.len(),
                resp_body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });

    let mut regen_cfg = (*ctx.state.cfg).clone();
    regen_cfg.summary.enabled = true;
    regen_cfg.summary.base_url = Some(format!("http://127.0.0.1:{llm_port}/v1"));
    regen_cfg.summary.api_key = "local-test-key".to_owned();
    regen_cfg.summary.model = "gemini-4-helium".to_owned();
    regen_cfg.summary.min_messages = 15;

    ctx.mock.take_requests();
    let reports = regenerate_daily_summaries_silent(
        ctx.state.db.pool(),
        &ctx.state.llm_http,
        None,
        &ctx.state.ai_cost,
        &regen_cfg,
        target_date,
        Some(GROUP),
    )
    .await
    .unwrap();
    llm_srv.abort();

    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].provider, "gemini");
    assert_eq!(reports[0].status, "ok");
    assert!(reports[0].saved);
    assert!(
        ctx.mock.take_requests().is_empty(),
        "silent regeneration must never call Telegram API"
    );

    let sent_prompt = captured_body.lock().unwrap().clone();
    assert!(sent_prompt.contains("Релиз пойдет ровно после всех тестов"));
    assert!(
        !sent_prompt.contains("NEXT_DAY_SHOULD_NOT_APPEAR"),
        "day_end_utc must exclude next-day messages"
    );

    let saved = load_latest_daily_summary(ctx.state.db.pool(), GROUP)
        .await
        .unwrap()
        .expect("regenerated summary must exist in DB");
    assert_eq!(saved.summary_date, target_date);
    assert!(saved.html.contains("Подготовка релиза"));
    assert!(saved.html.contains("/summary"));

    // Verify `chats.daily_summary_last_sent_date` was NOT touched by silent regeneration.
    let last_sent: Option<NaiveDate> =
        sqlx::query_scalar("SELECT daily_summary_last_sent_date FROM chats WHERE chat_id = $1")
            .bind(GROUP)
            .fetch_one(ctx.state.db.pool())
            .await
            .unwrap();
    assert!(
        last_sent.is_none(),
        "silent regeneration must not alter chats.daily_summary_last_sent_date"
    );

    // 4. Safety guard: when AI fails on a subsequent silent regen, the existing AI summary
    // must NOT be overwritten with a degraded stats-only fallback.
    let mut failing_cfg = regen_cfg.clone();
    failing_cfg.summary.base_url = Some("http://127.0.0.1:1/v1".to_owned());
    let fail_reports = regenerate_daily_summaries_silent(
        ctx.state.db.pool(),
        &ctx.state.llm_http,
        None,
        &ctx.state.ai_cost,
        &failing_cfg,
        target_date,
        Some(GROUP),
    )
    .await
    .unwrap();
    assert_eq!(fail_reports.len(), 1);
    assert!(
        !fail_reports[0].saved,
        "failed AI regen must not clobber existing saved summary"
    );
    let preserved = load_latest_daily_summary(ctx.state.db.pool(), GROUP)
        .await
        .unwrap()
        .expect("previous AI summary must remain intact");
    assert!(preserved.html.contains("Подготовка релиза"));

    sqlx::query("DELETE FROM analytics.ai_summary_runs WHERE chat_id = $1")
        .bind(GROUP)
        .execute(ctx.state.db.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM analytics.llm_usage_chat_monthly WHERE chat_id = $1")
        .bind(GROUP)
        .execute(ctx.state.db.pool())
        .await
        .unwrap();
    sqlx::query(
        "DELETE FROM analytics.llm_usage_daily WHERE day = $1 AND provider = 'gemini' AND model = 'gemini-4-helium' AND feature = 'summary'",
    )
    .bind(Utc::now().date_naive())
    .execute(ctx.state.db.pool())
    .await
    .unwrap();
    sqlx::query("DELETE FROM public.chat_daily_summaries WHERE chat_id = $1")
        .bind(GROUP)
        .execute(ctx.state.db.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM messages WHERE chat_id = $1")
        .bind(GROUP)
        .execute(ctx.state.db.pool())
        .await
        .unwrap();
}

#[tokio::test]
async fn mat_send_rich_message_fallback_and_guest_query_e2e() {
    use slovobot_pro::bot::inline::handle_guest_or_unknown_update;

    const GROUP: i64 = -1_009_933_001;
    const USER: i64 = 993_3001;
    let Some(mut ctx) = TestContext::new(&[GROUP], &[USER]).await else {
        return;
    };
    ctx.enable_all_modules(&[GROUP]).await;

    // Enable opt-in Bot API 10.x sendRichMessage on state.cfg.
    let mut cfg = (*ctx.state.cfg).clone();
    cfg.telegram.rich_messages = true;
    ctx.state.cfg = Arc::new(cfg);

    // Seed group messages with profanity so `/mat` renders a table.
    ctx.send(message(
        GROUP,
        1,
        USER,
        "ну блядь пиздец какая длинная проверка для рейтинга мата в чате",
    ))
    .await;

    // 1a. `sendRichMessage` succeeds -> Telegram receives `sendRichMessage` directly.
    ctx.mock.take_requests();
    ctx.mock.enqueue_ok(
        "sendRichMessage",
        json!({
            "message_id": 9001,
            "date": 1_700_000_000,
            "chat": chat(GROUP),
            "text": "rich"
        }),
    );
    ctx.send(message(GROUP, 2, USER, "/mat")).await;
    assert_eq!(ctx.mock.requests("sendRichMessage").len(), 1);
    assert_eq!(ctx.mock.requests("sendMessage").len(), 0);

    // 1b. `sendRichMessage` returns API 400 -> automatic fallback to HTML `sendMessage`.
    ctx.mock.take_requests();
    ctx.mock
        .enqueue_error("sendRichMessage", 400, "Bad Request: method not found");
    ctx.send(message(GROUP, 3, USER, "/mat")).await;
    assert_eq!(ctx.mock.requests("sendRichMessage").len(), 1);
    let fallback_msgs = ctx.mock.requests("sendMessage");
    assert_eq!(fallback_msgs.len(), 1);
    assert!(
        fallback_msgs[0].fields["text"]
            .as_str()
            .unwrap_or("")
            .contains("Рейтинг матершинников")
    );

    // 2. Bot API 10.5 `guest_message` -> `answerGuestQuery` (quote mode + private GIF isolation).
    // Note: in polling mode `teloxide` populates `UpdateKind::Error(raw)` with the full update JSON;
    // in webhook mode `telegram_webhook_handler` preserves raw JSON the same way.
    ctx.mock.take_requests();
    ctx.mock.set_response(
        "answerGuestQuery",
        json!({ "inline_message_id": "guest_inline_1" }),
    );
    let guest_update = teloxide::types::Update {
        id: teloxide::types::UpdateId(993_301),
        kind: teloxide::types::UpdateKind::Error(json!({
            "update_id": 993_301,
            "guest_message": {
                "guest_query_id": "gq_test_1",
                "from": user(USER),
                "text": "@e2etestbot q Привет гостю из теста"
            }
        })),
    };
    handle_guest_or_unknown_update(ctx.bot.clone(), guest_update, ctx.state.clone())
        .await
        .unwrap();
    let gq_reqs = ctx.mock.requests("answerGuestQuery");
    assert_eq!(gq_reqs.len(), 1);
    assert_eq!(gq_reqs[0].fields["guest_query_id"], "gq_test_1");

    // Seed an approved group-scoped GIF in `media_pool`, then verify:
    // (a) with `gif_pool_scope = "chat"`, guest `gif` query returns safe empty article (no cross-chat leak);
    // (b) with `gif_pool_scope = "global"` and `inline_public = FALSE`, still blocked;
    // (c) once explicitly approved (`inline_public = TRUE`), guest `gif` returns the cached GIF.
    // Query with a unique tag to stay isolated from parallel E2E tests sharing PostgreSQL.
    sqlx::query(
        "INSERT INTO media_pool (pool_kind, file_unique_id, file_id, source_chat_id, status, inline_tags)
         VALUES ('gif', 'guest_priv_gif_uid', 'guest_priv_gif_fid', $1, 'approved', 'guest_iso_tag')",
    )
    .bind(GROUP)
    .execute(ctx.state.db.pool())
    .await
    .unwrap();

    ctx.mock.take_requests();
    let gif_guest_update = teloxide::types::Update {
        id: teloxide::types::UpdateId(993_302),
        kind: teloxide::types::UpdateKind::Error(json!({
            "update_id": 993_302,
            "guest_message": {
                "guest_query_id": "gq_test_gif_chat",
                "from": user(USER),
                "text": "@e2etestbot gif guest_iso_tag"
            }
        })),
    };
    handle_guest_or_unknown_update(ctx.bot.clone(), gif_guest_update, ctx.state.clone())
        .await
        .unwrap();
    let gif_gq_reqs = ctx.mock.requests("answerGuestQuery");
    assert_eq!(gif_gq_reqs.len(), 1);
    assert_eq!(gif_gq_reqs[0].fields["guest_query_id"], "gq_test_gif_chat");
    assert_eq!(gif_gq_reqs[0].fields["result"]["type"], "article");

    let mut global_cfg = (*ctx.state.cfg).clone();
    global_cfg.storage.gif_pool_scope = "global".to_owned();
    ctx.state.cfg = Arc::new(global_cfg);
    // Even with `gif_pool_scope = "global"`, `inline_public = FALSE` rows must NOT leak to guest mode.
    ctx.mock.take_requests();
    let gif_guest_global_blocked = teloxide::types::Update {
        id: teloxide::types::UpdateId(993_303),
        kind: teloxide::types::UpdateKind::Error(json!({
            "update_id": 993_303,
            "guest_message": {
                "guest_query_id": "gq_test_gif_global_blocked",
                "from": user(USER),
                "text": "@e2etestbot gif guest_iso_tag"
            }
        })),
    };
    handle_guest_or_unknown_update(ctx.bot.clone(), gif_guest_global_blocked, ctx.state.clone())
        .await
        .unwrap();
    let gif_blocked_reqs = ctx.mock.requests("answerGuestQuery");
    assert_eq!(gif_blocked_reqs.len(), 1);
    assert_eq!(gif_blocked_reqs[0].fields["result"]["type"], "article");

    // Once explicitly approved for external inline publication, guest `gif` returns the cached GIF.
    sqlx::query(
        "UPDATE media_pool SET inline_public = TRUE, media_format = 'gif' WHERE file_unique_id = 'guest_priv_gif_uid'",
    )
    .execute(ctx.state.db.pool())
    .await
    .unwrap();
    ctx.state.inline_state.invalidate_public_cache();
    ctx.mock.take_requests();
    let gif_guest_global = teloxide::types::Update {
        id: teloxide::types::UpdateId(993_304),
        kind: teloxide::types::UpdateKind::Error(json!({
            "update_id": 993_304,
            "guest_message": {
                "guest_query_id": "gq_test_gif_global",
                "from": user(USER),
                "text": "@e2etestbot gif guest_iso_tag"
            }
        })),
    };
    handle_guest_or_unknown_update(ctx.bot.clone(), gif_guest_global, ctx.state.clone())
        .await
        .unwrap();
    let gif_global_reqs = ctx.mock.requests("answerGuestQuery");
    assert_eq!(gif_global_reqs.len(), 1);
    assert_eq!(gif_global_reqs[0].fields["result"]["type"], "gif");
}

#[tokio::test]
async fn public_avatar_fallback_and_quote_emoji_status_e2e() {
    use image::{ImageFormat, Rgba, RgbaImage};
    use std::io::Cursor;

    const GROUP: i64 = -100_880_991;
    const USER: i64 = 880_991;
    const GROUP2: i64 = -100_880_992;
    const USER_B: i64 = 880_992;
    const USER_C: i64 = 880_993;

    fn png(color: [u8; 4]) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(RgbaImage::from_pixel(32, 32, Rgba(color)))
            .write_to(&mut buf, ImageFormat::Png)
            .unwrap();
        buf.into_inner()
    }

    fn count_px(img: &RgbaImage, f: impl Fn([u8; 4]) -> bool) -> usize {
        img.pixels().filter(|p| f(p.0)).count()
    }
    let green =
        |img: &RgbaImage| count_px(img, |[r, g, b, a]| g > 160 && r < 140 && b < 160 && a > 200);
    let yellow =
        |img: &RgbaImage| count_px(img, |[r, g, b, a]| r > 210 && g > 160 && b < 110 && a > 200);

    let Some(ctx) = TestContext::new(&[GROUP, GROUP2], &[USER, USER_B, USER_C]).await else {
        return;
    };
    ctx.enable_all_modules(&[GROUP, GROUP2]).await;

    ctx.mock.set_file("pub_big.png", png([40, 220, 80, 255]));
    ctx.mock.set_file("status_ce.png", png([255, 210, 40, 255]));
    ctx.mock.set_response(
        "getchat",
        json!({
            "id": USER,
            "type": "private",
            "photo": {"small_file_id": "pub_small", "big_file_id": "pub_big"},
            "emoji_status_custom_emoji_id": "5368324170671202286",
            "accepted_gift_types": {
                "unlimited_gifts": false,
                "limited_gifts": false,
                "unique_gifts": false,
                "premium_subscription": false
            },
            "max_reaction_count": 1,
        }),
    );
    ctx.mock.set_response(
        "getcustomemojistickers",
        json!([{
            "custom_emoji_id": "5368324170671202286",
            "type": "custom_emoji",
            "width": 100,
            "height": 100,
            "is_animated": false,
            "is_video": false,
            "needs_repainting": false,
            "file_id": "status_ce",
            "file_unique_id": "u_status_ce",
        }]),
    );
    ctx.mock
        .set_response("getchatmember", member(USER_B, "member"));

    // 1) GROUP: /q в ответ на сообщение USER - fallback на публичное фото
    //    плюс premium emoji-статус рядом с ником.
    let quoted = message(GROUP, 1, USER, "Проверка публичной аватарки");
    ctx.send(quoted.clone()).await;
    ctx.mock.take_requests();
    ctx.send(reply(message(GROUP, 2, USER, "/q"), quoted)).await;
    ctx.drain().await;

    assert!(
        !ctx.mock.requests("getUserProfilePhotos").is_empty(),
        "getUserProfilePhotos must be called"
    );
    assert!(
        !ctx.mock.requests("getChat").is_empty(),
        "getChat fallback must be called"
    );
    assert!(
        !ctx.mock.requests("getCustomEmojiStickers").is_empty(),
        "getCustomEmojiStickers must be called"
    );
    let file_ids: Vec<String> = ctx
        .mock
        .requests("getFile")
        .iter()
        .map(|r| r.fields["file_id"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert!(
        file_ids.iter().any(|f| f == "pub_big"),
        "getFile for pub_big: {file_ids:?}"
    );
    assert!(
        file_ids.iter().any(|f| f == "status_ce"),
        "getFile for status_ce: {file_ids:?}"
    );
    let downloaded: Vec<String> = ctx
        .mock
        .requests("GET_FILE")
        .iter()
        .map(|r| {
            r.fields["file_path"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    assert!(downloaded.iter().any(|p| p == "pub_big.png"));
    assert!(downloaded.iter().any(|p| p == "status_ce.png"));

    let quote_img = image::load_from_memory(&sent_quote_sticker(&ctx.mock, GROUP))
        .unwrap()
        .to_rgba8();
    assert!(
        green(&quote_img) > 100,
        "quote sticker must contain green avatar pixels"
    );
    assert!(
        yellow(&quote_img) > 100,
        "quote sticker must contain yellow status pixels"
    );

    // 2) GROUP2: регистрация USER_B и USER_C до /pidor (в Reg-режиме нет автозаписи).
    ctx.send(message(GROUP2, 1, USER_B, "/reg")).await;
    ctx.drain().await;
    ctx.send(message(GROUP2, 2, USER_C, "/reg")).await;
    ctx.drain().await;
    ctx.mock.take_requests();

    // 2) GROUP2: /pidor от USER_B - публичное фото в стикере дня.
    ctx.send(message(GROUP2, 3, USER_B, "/pidor")).await;
    ctx.drain().await;

    assert!(
        !ctx.mock.requests("getChat").is_empty(),
        "getChat must be called for daily sticker"
    );
    let file_ids2: Vec<String> = ctx
        .mock
        .requests("getFile")
        .iter()
        .map(|r| r.fields["file_id"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert!(
        file_ids2.iter().any(|f| f == "pub_big"),
        "getFile for pub_big in daily flow: {file_ids2:?}"
    );

    let daily_req = only_request(&ctx.mock, "sendSticker");
    let daily_bytes = daily_req
        .files
        .first()
        .map(|f| f.bytes.clone())
        .unwrap_or_default();
    let daily_img = image::load_from_memory(&daily_bytes).unwrap().to_rgba8();
    assert!(
        green(&daily_img) > 100,
        "daily sticker must contain green public photo pixels"
    );
}

#[tokio::test]
async fn quote_renders_sticker_and_gif_previews_e2e() {
    use image::{ImageFormat, Rgba, RgbaImage};
    use std::io::Cursor;

    const GROUP: i64 = -100_881_001;
    const USER: i64 = 881_001;

    fn png(color: [u8; 4]) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(RgbaImage::from_pixel(32, 32, Rgba(color)))
            .write_to(&mut buf, ImageFormat::Png)
            .unwrap();
        buf.into_inner()
    }

    fn count_px(img: &RgbaImage, f: impl Fn([u8; 4]) -> bool) -> usize {
        img.pixels().filter(|p| f(p.0)).count()
    }

    let cyan =
        |img: &RgbaImage| count_px(img, |[r, g, b, a]| r < 140 && g > 160 && b > 160 && a > 200);
    let magenta =
        |img: &RgbaImage| count_px(img, |[r, g, b, a]| r > 160 && g < 140 && b > 160 && a > 200);
    let green =
        |img: &RgbaImage| count_px(img, |[r, g, b, a]| r < 140 && g > 160 && b < 160 && a > 200);
    let orange = |img: &RgbaImage| {
        count_px(img, |[r, g, b, a]| {
            r > 210 && g > 80 && g < 180 && b < 120 && a > 200
        })
    };
    let dark_top_left = |img: &RgbaImage| {
        let (w, h) = img.dimensions();
        img.enumerate_pixels()
            .filter(|(x, y, p)| {
                let [r, g, b, a] = p.0;
                *x < w / 2 && *y < h / 2 && a > 200 && r < 90 && g < 90 && b < 90
            })
            .count()
    };
    let file_ids = |mock: &MockTelegram| -> Vec<String> {
        mock.requests("getFile")
            .iter()
            .map(|r| r.fields["file_id"].as_str().unwrap_or_default().to_owned())
            .collect()
    };

    fn media_message(chat_id: i64, id: i32, from: i64, field: &str, content: Value) -> Value {
        let mut msg = message(chat_id, id, from, "");
        msg.as_object_mut().unwrap().remove("text");
        msg[field] = content;
        msg
    }

    let Some(ctx) = TestContext::new(&[GROUP], &[USER]).await else {
        return;
    };
    ctx.enable_all_modules(&[GROUP]).await;

    // Пре-сид Twemoji для 🔥 (U+1F525), чтобы тест проходил под TWEMOJI_OFFLINE=1.
    let twemoji_dir = ctx.state.cfg.storage.cache_dir.join("twemoji");
    std::fs::create_dir_all(&twemoji_dir).unwrap();
    std::fs::write(twemoji_dir.join("1f525.png"), png([255, 110, 48, 255])).unwrap();

    ctx.mock.set_file("st_static.png", png([40, 220, 220, 255]));
    ctx.mock.set_file("tgs_thumb.png", png([230, 50, 230, 255]));
    ctx.mock.set_file("anim_thumb.png", png([40, 220, 80, 255]));

    // Кейс A: статичный .webp стикер берется из самого файла.
    let st_static = media_message(
        GROUP,
        10,
        USER,
        "sticker",
        json!({
            "file_id": "st_static",
            "file_unique_id": "u_st_static",
            "type": "regular",
            "width": 512,
            "height": 512,
            "is_animated": false,
            "is_video": false,
            "emoji": "😎",
        }),
    );
    ctx.send(st_static.clone()).await;
    ctx.drain().await;
    ctx.mock.take_requests();
    ctx.send(reply(message(GROUP, 11, USER, "/q"), st_static))
        .await;
    ctx.drain().await;

    let ids = file_ids(&ctx.mock);
    assert!(
        ids.iter().any(|f| f == "st_static"),
        "getFile st_static must be called: {ids:?}"
    );
    let img = image::load_from_memory(&sent_quote_sticker(&ctx.mock, GROUP))
        .unwrap()
        .to_rgba8();
    assert!(cyan(&img) > 100, "quote must contain cyan sticker pixels");
    ctx.mock.take_requests();

    // Кейс B: анимированный .tgs с thumbnail берет thumbnail, а не сам tgs-файл.
    let tgs_with_thumb = media_message(
        GROUP,
        20,
        USER,
        "sticker",
        json!({
            "file_id": "tgs_raw",
            "file_unique_id": "u_tgs_raw",
            "type": "regular",
            "width": 320,
            "height": 320,
            "is_animated": true,
            "is_video": false,
            "emoji": "🎩",
            "thumbnail": {
                "file_id": "tgs_thumb",
                "file_unique_id": "u_tgs_thumb",
                "width": 512,
                "height": 512,
            },
        }),
    );
    ctx.send(tgs_with_thumb.clone()).await;
    ctx.drain().await;
    ctx.mock.take_requests();
    ctx.send(reply(message(GROUP, 21, USER, "/q"), tgs_with_thumb))
        .await;
    ctx.drain().await;

    let ids = file_ids(&ctx.mock);
    assert!(
        ids.iter().any(|f| f == "tgs_thumb"),
        "getFile tgs_thumb must be called: {ids:?}"
    );
    assert!(
        !ids.iter().any(|f| f == "tgs_raw"),
        "tgs_raw must not be downloaded: {ids:?}"
    );
    let img = image::load_from_memory(&sent_quote_sticker(&ctx.mock, GROUP))
        .unwrap()
        .to_rgba8();
    assert!(
        magenta(&img) > 100,
        "quote must contain magenta thumbnail pixels"
    );
    ctx.mock.take_requests();

    // Кейс C: анимированный .tgs без thumbnail дает фолбэк Twemoji 🔥.
    let tgs_bare = media_message(
        GROUP,
        30,
        USER,
        "sticker",
        json!({
            "file_id": "tgs_nothumb",
            "file_unique_id": "u_tgs_nothumb",
            "type": "regular",
            "width": 320,
            "height": 320,
            "is_animated": true,
            "is_video": false,
            "emoji": "🔥",
        }),
    );
    ctx.send(tgs_bare.clone()).await;
    ctx.drain().await;
    ctx.mock.take_requests();
    ctx.send(reply(message(GROUP, 31, USER, "/q"), tgs_bare))
        .await;
    ctx.drain().await;

    let ids = file_ids(&ctx.mock);
    assert!(
        !ids.iter().any(|f| f == "tgs_nothumb"),
        "tgs_nothumb must not be downloaded: {ids:?}"
    );
    let img = image::load_from_memory(&sent_quote_sticker(&ctx.mock, GROUP))
        .unwrap()
        .to_rgba8();
    assert!(
        orange(&img) > 100,
        "quote must contain orange twemoji fallback pixels"
    );
    ctx.mock.take_requests();

    // Кейс D: MP4-анимация с thumbnail использует thumbnail и бейдж «GIF»,
    // при этом anim_mp4 остается проиндексированным в media_pool для /gif.
    let anim = media_message(
        GROUP,
        40,
        USER,
        "animation",
        json!({
            "file_id": "anim_mp4",
            "file_unique_id": "u_anim_mp4",
            "width": 480,
            "height": 270,
            "duration": 2,
            "mime_type": "video/mp4",
            "thumbnail": {
                "file_id": "anim_thumb",
                "file_unique_id": "u_anim_thumb",
                "width": 160,
                "height": 90,
            },
        }),
    );
    ctx.send(anim.clone()).await;
    ctx.drain().await;
    ctx.mock.take_requests();
    ctx.send(reply(message(GROUP, 41, USER, "/q"), anim)).await;
    ctx.drain().await;

    let ids = file_ids(&ctx.mock);
    assert!(
        ids.iter().any(|f| f == "anim_thumb"),
        "getFile anim_thumb must be called: {ids:?}"
    );
    assert!(
        !ids.iter().any(|f| f == "anim_mp4"),
        "anim_mp4 must not be downloaded for the quote: {ids:?}"
    );
    let img = image::load_from_memory(&sent_quote_sticker(&ctx.mock, GROUP))
        .unwrap()
        .to_rgba8();
    assert!(
        green(&img) > 100,
        "quote must contain green thumbnail pixels"
    );
    assert!(
        dark_top_left(&img) > 10,
        "GIF badge capsule must sit in the top-left corner"
    );

    let indexed: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM media_pool WHERE file_id = $1 AND source_chat_id = $2",
    )
    .bind("anim_mp4")
    .bind(GROUP)
    .fetch_one(ctx.pool())
    .await
    .unwrap();
    assert!(
        indexed > 0,
        "anim_mp4 must stay indexed in media_pool for /gif"
    );
}

#[tokio::test]
async fn admin_status_cache_caches_ok_skips_errors_and_invalidates() {
    const GROUP: i64 = -1008880991;
    const USER: i64 = 880991;
    let Some(mut ctx) = TestContext::new(&[GROUP], &[USER]).await else {
        return;
    };

    let mut cfg = (*ctx.state.cfg).clone();
    cfg.telegram.admin_cache_ttl_secs = 180;
    ctx.state.cfg = Arc::new(cfg);
    ctx.state.admin_status_cache = Cache::builder()
        .max_capacity(100)
        .time_to_live(Duration::from_secs(180))
        .support_invalidation_closures()
        .build();

    let is_admin = || async {
        slovobot_pro::bot::telegram::is_chat_admin_cached(
            &ctx.bot,
            &ctx.state,
            teloxide::types::ChatId(GROUP),
            teloxide::types::UserId(USER as u64),
        )
        .await
    };

    ctx.mock
        .enqueue_error("getChatMember", 500, "Internal Server Error");
    assert!(!is_admin().await);
    assert_eq!(ctx.mock.requests("getChatMember").len(), 1);

    ctx.mock
        .enqueue_ok("getChatMember", member(USER, "administrator"));
    assert!(is_admin().await);
    assert_eq!(ctx.mock.requests("getChatMember").len(), 2);

    assert!(is_admin().await);
    assert_eq!(ctx.mock.requests("getChatMember").len(), 2);

    ctx.state.chat_settings().invalidate_chat(GROUP);
    ctx.mock.enqueue_ok("getChatMember", member(USER, "member"));
    assert!(!is_admin().await);
    assert_eq!(ctx.mock.requests("getChatMember").len(), 3);
}

#[cfg(feature = "miniapp")]
#[tokio::test]
async fn v1_14_miniapp_personal_card_share_and_privacy() {
    use serde_json::{Value, json};
    use slovobot_pro::webapp::auth::hmac_sha256;
    use slovobot_pro::webapp::build_router;
    use slovobot_pro::webapp::middleware::WebAppRuntime;
    use std::sync::Arc;
    use tokio::net::TcpListener;

    const GROUP: i64 = -1008880970;
    const U1: i64 = 880971;
    const U_ZERO: i64 = 880972;
    const OUTSIDER: i64 = 880979;

    fn signed_init_data(secret_key: &[u8; 32], user_id: i64) -> String {
        let auth_date = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock")
                .as_secs(),
        )
        .expect("auth_date fits i64");
        let auth_date_s = auth_date.to_string();
        let user = serde_json::json!({ "id": user_id, "first_name": "Tester" }).to_string();
        let mut pairs = [("auth_date", auth_date_s.as_str()), ("user", user.as_str())];
        pairs.sort_unstable();
        let dcs = pairs
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("\n");
        let hash: String = hmac_sha256(secret_key, dcs.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        format!("auth_date={auth_date_s}&user={user}&hash={hash}")
    }

    fn embedded(v: &Value) -> Value {
        match v {
            Value::String(s) => serde_json::from_str(s).unwrap_or(Value::Null),
            other => other.clone(),
        }
    }

    fn as_bool_loose(v: &Value) -> bool {
        match v {
            Value::Bool(b) => *b,
            Value::String(s) => s == "true",
            _ => false,
        }
    }

    let Some(mut ctx) = TestContext::new(&[GROUP], &[U1, U_ZERO, OUTSIDER]).await else {
        return;
    };

    // Слушатели занимаем до правок cfg: public_url и api_url должны быть
    // заданы до построения WebAppRuntime, иначе resolved_share_photo_base
    // отклонит loopback-адрес.
    let listener1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base1 = format!("http://{}", listener1.local_addr().unwrap());
    let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let _base2 = format!("http://{}", listener2.local_addr().unwrap());
    let base2 = _base2;

    Arc::make_mut(&mut ctx.state.cfg).telegram.token = "123456:E2E_TEST_TOKEN".to_owned();
    Arc::make_mut(&mut ctx.state.cfg).webapp.enabled = true;
    Arc::make_mut(&mut ctx.state.cfg).webapp.short_name = "app".to_owned();
    Arc::make_mut(&mut ctx.state.cfg).webapp.secret = Some("e2e-miniapp-secret".to_owned());
    Arc::make_mut(&mut ctx.state.cfg).telegram.api_url = Some(ctx.mock.url().to_string());
    Arc::make_mut(&mut ctx.state.cfg).webapp.public_url = Some(base1.clone());
    Arc::make_mut(&mut ctx.state.cfg).cooldowns.user_secs = 0;
    Arc::make_mut(&mut ctx.state.cfg).cooldowns.global_secs = 0;

    let bot_token = "123456:E2E_TEST_TOKEN".to_owned();
    let secret_key = hmac_sha256(b"WebAppData", bot_token.as_bytes());
    let signing_secret: Vec<u8> = b"e2e-miniapp-secret".to_vec();

    ctx.enable_all_modules(&[GROUP]).await;

    // Синхрофазотрон встречается 3 раза и становится топ-словом U1.
    let seed_texts = [
        "синхрофазотрон синхрофазотрон синхрофазотрон",
        "обычный текст для статистики чата",
        "еще одно обычное сообщение",
        "финальное сообщение перед карточкой",
    ];
    for (i, text) in seed_texts.into_iter().enumerate() {
        ctx.send(message(GROUP, 880_971 + i as i32, U1, text)).await;
    }
    ctx.drain().await;

    // Обновляем заголовок чата после приема сообщений, чтобы ingest не перезаписал его.
    sqlx::query(
        "UPDATE chats SET title = 'Секретный штаб', archive_texts = TRUE WHERE chat_id = $1",
    )
    .bind(GROUP)
    .execute(ctx.state.db.pool())
    .await
    .unwrap();

    sqlx::query("DELETE FROM chat_achievements WHERE chat_id = $1 AND user_id = $2")
        .bind(GROUP)
        .bind(U1)
        .execute(ctx.state.db.pool())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO chat_achievements (chat_id, user_id, achievement_id, level, unlocked_at, backfilled) VALUES ($1, $2, 'stats_regular', 1, NOW(), FALSE)",
    )
    .bind(GROUP)
    .bind(U1)
    .execute(ctx.state.db.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO rep_balances (chat_id, user_id, balance) VALUES ($1, $2, 42) \
         ON CONFLICT (chat_id, user_id) DO UPDATE SET balance = 42",
    )
    .bind(GROUP)
    .bind(U1)
    .execute(ctx.state.db.pool())
    .await
    .unwrap();
    // stats_comeback (title "Возвращение") намеренно не разблокирован.

    ctx.mock.set_response(
        "savePreparedInlineMessage",
        json!({
            "id": "prep_w2_1",
            "expiration_date": 1893456000,
        }),
    );

    let rt1 = Arc::new(WebAppRuntime::new(
        ctx.bot.clone(),
        ctx.state.clone(),
        bot_token.clone(),
        signing_secret.clone(),
    ));
    let app1 = build_router(rt1);
    let server1 = tokio::spawn(async move {
        let _ = axum::serve(listener1, app1).await;
    });

    // Второй роутер с public_url = None: fallback в article.
    let mut state2 = ctx.state.clone();
    {
        let mut cfg = (*state2.cfg).clone();
        cfg.webapp.public_url = None;
        state2.cfg = Arc::new(cfg);
    }
    let rt2 = Arc::new(WebAppRuntime::new(
        ctx.bot.clone(),
        state2,
        bot_token,
        signing_secret,
    ));
    let app2 = build_router(rt2);
    let server2 = tokio::spawn(async move {
        let _ = axum::serve(listener2, app2).await;
    });

    let client = reqwest::Client::new();
    let auth_u1 = format!("tma {}", signed_init_data(&secret_key, U1));
    let auth_u0 = format!("tma {}", signed_init_data(&secret_key, U_ZERO));
    let auth_out = format!("tma {}", signed_init_data(&secret_key, OUTSIDER));

    // 1. Чужой пользователь: 403 на карточку и на share. Отказ не кэшируется,
    // поэтому getChatMember ставим в очередь перед каждым вызовом.
    ctx.mock
        .enqueue_ok("getChatMember", member(OUTSIDER, "left"));
    let resp = client
        .get(format!("{base1}/api/v1/stats/me/card?chat_id={GROUP}"))
        .header("Authorization", auth_out.as_str())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);

    ctx.mock
        .enqueue_ok("getChatMember", member(OUTSIDER, "left"));
    let resp = client
        .post(format!("{base1}/api/v1/stats/me/share"))
        .header("Authorization", auth_out.as_str())
        .json(&json!({ "chat_id": GROUP }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);

    // 2. Карточка U1: 200 и PNG. Позитивный ответ кэшируется в member_cache.
    ctx.mock.enqueue_ok("getChatMember", member(U1, "member"));
    let resp = client
        .get(format!("{base1}/api/v1/stats/me/card?chat_id={GROUP}"))
        .header("Authorization", auth_u1.as_str())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let card_png = resp.bytes().await.unwrap();
    assert!(card_png.starts_with(b"\x89PNG\r\n\x1a\n"));

    // 3. Все поля выключены: 400 no_fields_selected.
    let resp = client
        .get(format!(
            "{base1}/api/v1/stats/me/card?chat_id={GROUP}&show_messages=false&show_lexicon=false&show_reputation=false&show_achievements=false&show_top_words=false"
        ))
        .header("Authorization", auth_u1.as_str())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "no_fields_selected");

    // 4. U_ZERO без сообщений: карточка только с достижениями все равно рендерится.
    ctx.mock
        .enqueue_ok("getChatMember", member(U_ZERO, "member"));
    let resp = client
        .get(format!(
            "{base1}/api/v1/stats/me/card?chat_id={GROUP}&show_messages=false&show_lexicon=false&show_reputation=false&show_achievements=true&show_top_words=false"
        ))
        .header("Authorization", auth_u0.as_str())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let zero_png = resp.bytes().await.unwrap();
    assert!(zero_png.starts_with(b"\x89PNG\r\n\x1a\n"));

    // 5. Share по умолчанию: photo, allow-флаги все true, caption без
    // заголовка чата и топ-слова, но с разлоченным достижением.
    let resp = client
        .post(format!("{base1}/api/v1/stats/me/share"))
        .header("Authorization", auth_u1.as_str())
        .json(&json!({ "chat_id": GROUP }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["prepared_message_id"], "prep_w2_1");

    let saves = ctx.mock.requests("savePreparedInlineMessage");
    let last = saves.last().expect("savePreparedInlineMessage captured");
    let result = embedded(&last.fields["result"]);
    assert!(as_bool_loose(&last.fields["allow_group_chats"]));
    assert!(as_bool_loose(&last.fields["allow_user_chats"]));
    assert!(as_bool_loose(&last.fields["allow_channel_chats"]));
    assert_eq!(result["type"], "photo");
    let card_id = result["id"].as_str().expect("statcard id");
    assert!(card_id.starts_with("statcard_"));
    assert!(!card_id.contains(&GROUP.to_string()));
    assert!(!card_id.contains(&GROUP.abs().to_string()));
    let caption = result["caption"].as_str().expect("caption");
    assert!(!caption.contains("Секретный штаб"));
    assert!(!caption.contains("Синхрофазотрон"));
    assert!(!caption.contains("синхрофазотрон"));
    assert!(caption.contains("Свой в чате"));
    assert!(caption.contains("42"));
    assert!(!caption.contains("Возвращение"));
    assert!(result.get("reply_markup").is_none_or(|v| v.is_null()));

    // photo_url отдается без авторизации.
    let photo_url = result["photo_url"].as_str().expect("photo_url");
    let resp = client.get(photo_url).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    assert!(content_type.starts_with("image/jpeg"));
    let photo_bytes = resp.bytes().await.unwrap();
    assert!(photo_bytes.starts_with(&[0xFF, 0xD8]));

    let resp = client
        .get(format!("{base1}/api/v1/share-cards/not-valid.jpg"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404);
    let resp = client
        .get(format!(
            "{base1}/api/v1/share-cards/00000000000000000000000000000000.jpg"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404);

    // 6. Share с show_chat_title: заголовок чата в caption и кнопка startapp.
    let resp = client
        .post(format!("{base1}/api/v1/stats/me/share"))
        .header("Authorization", auth_u1.as_str())
        .json(&json!({ "chat_id": GROUP, "show_chat_title": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["prepared_message_id"], "prep_w2_1");

    let saves = ctx.mock.requests("savePreparedInlineMessage");
    let last = saves.last().expect("savePreparedInlineMessage captured");
    let result = embedded(&last.fields["result"]);
    let caption = result["caption"].as_str().expect("caption");
    assert!(caption.contains("Секретный штаб"));
    let button_url = result["reply_markup"]["inline_keyboard"][0][0]["url"]
        .as_str()
        .expect("startapp button url");
    assert!(button_url.contains("t.me/e2etestbot/app?startapp="));

    // 7. Rate limit: устойчивый цикл (на медленном debug CI бакет может успеть подзарядиться).
    let mut seen_ok = false;
    let mut seen_429 = false;
    for _ in 0..10 {
        let resp = client
            .post(format!("{base1}/api/v1/stats/me/share"))
            .header("Authorization", auth_u1.as_str())
            .json(&json!({ "chat_id": GROUP }))
            .send()
            .await
            .unwrap();
        let status = resp.status();
        if status == 200 {
            seen_ok = true;
        } else if status == 429 {
            let body: Value = resp.json().await.unwrap();
            assert_eq!(body["error"], "rate_limited");
            seen_429 = true;
            break;
        } else {
            panic!("unexpected status in rate limit loop: {status}");
        }
    }
    assert!(seen_ok, "expected at least one 200 before rate limit");
    assert!(seen_429, "expected 429 rate_limited within 10 attempts");

    // 8. Все поля выключены на share: 400 no_fields_selected (на U_ZERO).
    let resp = client
        .post(format!("{base1}/api/v1/stats/me/share"))
        .header("Authorization", auth_u0.as_str())
        .json(&json!({
            "chat_id": GROUP,
            "show_messages": false,
            "show_lexicon": false,
            "show_reputation": false,
            "show_achievements": false,
            "show_top_words": false,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "no_fields_selected");

    // 9. public_url = None + archive_texts = FALSE + show_top_words = true (на U1 на втором роутере):
    // article fallback без утечки названия чата, chat_id, архивных топ-слов и reply_markup.
    sqlx::query("UPDATE chats SET archive_texts = FALSE WHERE chat_id = $1")
        .bind(GROUP)
        .execute(ctx.state.db.pool())
        .await
        .unwrap();
    ctx.mock.enqueue_ok("getChatMember", member(U1, "member"));
    let resp = client
        .post(format!("{base2}/api/v1/stats/me/share"))
        .header("Authorization", auth_u1.as_str())
        .json(&json!({ "chat_id": GROUP, "show_top_words": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["prepared_message_id"], "prep_w2_1");

    let saves = ctx.mock.requests("savePreparedInlineMessage");
    let last = saves.last().expect("savePreparedInlineMessage captured");
    let result = embedded(&last.fields["result"]);
    assert_eq!(result["type"], "article");
    let article_text = result["input_message_content"]["message_text"]
        .as_str()
        .unwrap_or_default();
    assert!(!article_text.contains("Секретный штаб"));
    assert!(!article_text.contains(&GROUP.to_string()));
    assert!(!article_text.contains("синхрофазотрон") && !article_text.contains("Синхрофазотрон"));
    assert!(result.get("reply_markup").is_none_or(|v| v.is_null()));

    sqlx::query("UPDATE chats SET archive_texts = TRUE WHERE chat_id = $1")
        .bind(GROUP)
        .execute(ctx.state.db.pool())
        .await
        .unwrap();

    server1.abort();
    server2.abort();
}

#[cfg(feature = "reputation")]
#[tokio::test]
async fn v1_14_1_tag_and_untag_work_on_non_forum_root_replies_and_retry_thread_not_found() {
    use teloxide::types::ThreadId;

    const GROUP: i64 = -100_971_410_001;
    const ADMIN: i64 = 71_411;
    const BOB: i64 = 71_412;

    let Some(ctx) = TestContext::new(&[GROUP], &[ADMIN, BOB]).await else {
        return;
    };
    ctx.enable_all_modules(&[GROUP]).await;
    // Длинная длительность, чтобы параллельный expiry tick (now + 30 мин) в v1_7 не захватил строку.
    sqlx::query("UPDATE chats SET tag_vote_duration_mins = 120 WHERE chat_id = $1")
        .bind(GROUP)
        .execute(ctx.pool())
        .await
        .unwrap();

    // Супергруппа без тем (is_forum = FALSE): корневое сообщение имеет message_thread_id,
    // и Telegram кладет тот же id в reply к reply_to_message. Бот не имеет права
    // пробрасывать message_thread_id в ответные sendMessage, иначе получаем
    // «Bad Request: message thread not found».
    ctx.send(message(GROUP, 1, ADMIN, "шапка ветки")).await;
    let root = message(GROUP, 2, BOB, "корень ветки");
    ctx.send(root.clone()).await;
    ctx.drain().await;

    // 1. `/tag` в ответ на корень: голосование открывается, poll уходит без thread id.
    ctx.mock.set_response(
        "getChatMember",
        json!({
            "status": "member",
            "user": user(BOB),
            "can_manage_tags": true,
        }),
    );
    ctx.mock
        .set_response("sendMessage", message(GROUP, 50, BOT_ID, "poll"));
    ctx.mock.take_requests();

    let mut tag_cmd = message(GROUP, 10, ADMIN, "/tag Тесттег");
    tag_cmd["is_topic_message"] = json!(false);
    tag_cmd["message_thread_id"] = json!(2);
    ctx.send(reply(tag_cmd, root.clone())).await;
    ctx.drain().await;

    let poll_req = only_request(&ctx.mock, "sendMessage");
    assert_eq!(poll_req.fields["chat_id"], GROUP);
    assert!(
        poll_req.fields["text"]
            .as_str()
            .unwrap_or_default()
            .contains("Тесттег"),
        "tag vote poll must carry the tag: {poll_req:?}"
    );
    assert!(
        poll_req.fields.get("message_thread_id").is_none(),
        "non-forum supergroup must not forward message_thread_id into the poll"
    );
    let open_votes: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM tag_votes WHERE chat_id = $1 AND status = 'open'")
            .bind(GROUP)
            .fetch_one(ctx.pool())
            .await
            .unwrap();
    assert!(open_votes >= 1, "tag vote must be stored: {open_votes}");

    // Закрываем голосование шага 1 в БД, чтобы /untag в шаге 2 не упал в guard
    // уже открытого голосования.
    sqlx::query("UPDATE tag_votes SET status = 'rejected' WHERE chat_id = $1")
        .bind(GROUP)
        .execute(ctx.pool())
        .await
        .unwrap();

    // 2. `/untag` в ответ на корень: тот же путь, тоже без message_thread_id.
    let tagged = json!({
        "status": "member",
        "user": user(BOB),
        "tag": "Старый",
        "can_manage_tags": true,
    });
    ctx.mock.set_response("getChatMember", tagged);
    ctx.mock.take_requests();

    let mut untag_cmd = message(GROUP, 11, ADMIN, "/untag");
    untag_cmd["is_topic_message"] = json!(false);
    untag_cmd["message_thread_id"] = json!(2);
    ctx.send(reply(untag_cmd, root)).await;
    ctx.drain().await;

    let set_tag_reqs = ctx.mock.requests("setChatMemberTag");
    let untag_msgs = ctx.mock.requests("sendMessage");
    let applied = set_tag_reqs
        .iter()
        .any(|req| req.fields["chat_id"] == GROUP && req.fields["tag"].as_str() == Some(""));
    let open_removal: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT proposed_tag, previous_tag FROM tag_votes WHERE chat_id = $1 AND status = 'open'",
    )
    .bind(GROUP)
    .fetch_optional(ctx.pool())
    .await
    .unwrap();
    let voted = open_removal.as_ref().is_some_and(|(proposed, previous)| {
        proposed.is_empty() && previous.as_deref() == Some("Старый")
    }) && untag_msgs.iter().any(|req| {
        req.fields["text"]
            .as_str()
            .unwrap_or_default()
            .contains("Старый")
    });
    assert!(
        applied || voted,
        "/untag on a root reply must apply directly or open a vote, msgs: {untag_msgs:?}"
    );
    for req in set_tag_reqs.iter().chain(untag_msgs.iter()) {
        assert!(
            req.fields.get("message_thread_id").is_none(),
            "untag on a root reply must not carry message_thread_id: {req:?}"
        );
    }
    sqlx::query("DELETE FROM tag_votes WHERE chat_id = $1")
        .bind(GROUP)
        .execute(ctx.pool())
        .await
        .unwrap();

    // 3. send_user_only_html ретраит «message thread not found» без thread id.
    ctx.mock.take_requests();
    ctx.mock
        .enqueue_error("sendMessage", 400, "Bad Request: message thread not found");
    ctx.mock
        .enqueue_ok("sendMessage", message(GROUP, 60, BOT_ID, "подсказка"));
    let sent = slovobot_pro::bot::telegram::send_user_only_html(
        &ctx.bot,
        &ctx.state,
        ChatId(GROUP),
        Some(ThreadId(MessageId(999))),
        ADMIN as u64,
        "подсказка",
        None,
    )
    .await;
    assert!(
        sent.is_ok(),
        "thread-not-found must be retried, got {sent:?}"
    );
    assert!(
        sent.unwrap().is_some(),
        "retry must deliver the hint message"
    );

    let thread_msgs = ctx.mock.requests("sendMessage");
    assert_eq!(thread_msgs.len(), 2, "one failed and one retried attempt");
    assert_eq!(thread_msgs[0].fields["message_thread_id"], json!(999));
    assert!(
        thread_msgs[1].fields.get("message_thread_id").is_none(),
        "retry must drop message_thread_id: {:?}",
        thread_msgs[1]
    );
    assert_eq!(thread_msgs[1].fields["text"], json!("подсказка"));
    ctx.mock.take_requests();
}

#[tokio::test]
async fn summary_yesterday_gate_callbacks_and_today_direct_delivery_e2e() {
    use slovobot_pro::features::ai_summary::save_daily_summary;

    const GATE_CHAT: i64 = -1_009_932_099;
    const OWNER: i64 = 993_2091;
    const STRANGER: i64 = 993_2092;

    let Some(ctx) = TestContext::new(&[GATE_CHAT], &[OWNER, STRANGER]).await else {
        return;
    };
    ctx.enable_all_modules(&[GATE_CHAT]).await;
    let pool = ctx.state.db.pool();
    sqlx::query(
        "UPDATE chats SET daily_summary_enabled = TRUE, archive_texts = TRUE WHERE chat_id = $1",
    )
    .bind(GATE_CHAT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO daily_game_settings (chat_id, timezone) VALUES ($1, 'Asia/Yekaterinburg') \
         ON CONFLICT (chat_id) DO UPDATE SET timezone = EXCLUDED.timezone",
    )
    .bind(GATE_CHAT)
    .execute(pool)
    .await
    .unwrap();
    for (uid, name) in [(OWNER, "Аня"), (STRANGER, "Боб")] {
        slovobot_pro::db::archive::upsert_user(pool, uid, None, name, None, false)
            .await
            .unwrap();
    }

    let local_date: chrono::NaiveDate =
        sqlx::query_scalar("SELECT (now() AT TIME ZONE 'Asia/Yekaterinburg')::date")
            .fetch_one(pool)
            .await
            .unwrap();
    let panel = json!({
        "message_id": 9001,
        "date": 1_798_750_000,
        "chat": {"id": GATE_CHAT, "type": "supergroup", "title": "Summary gate"},
        "from": user(BOT_ID),
        "text": "gate"
    });
    let save_only = |date: chrono::NaiveDate, html: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query("DELETE FROM public.chat_daily_summaries WHERE chat_id = $1")
                .bind(GATE_CHAT)
                .execute(&pool)
                .await
                .unwrap();
            save_daily_summary(&pool, GATE_CHAT, date, html)
                .await
                .unwrap();
        }
    };
    let deleted_any = || {
        ctx.mock
            .requests("deleteEphemeralMessage")
            .into_iter()
            .chain(ctx.mock.requests("deleteMessage"))
            .next()
            .is_some()
    };
    let share_callback_data = |markup: &Value| -> String {
        let raw = markup.to_string();
        let start = raw.find("\"sh:").expect("share button") + 1;
        raw[start..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == ':')
            .collect()
    };

    // 1. Yesterday's summary requires confirmation with timezone and 21:55 notice.
    let yesterday = local_date - chrono::Days::new(1);
    let show = format!("sum:show:{OWNER}:{}", yesterday.format("%Y%m%d"));
    let hide = format!("sum:hide:{OWNER}");
    save_only(yesterday, "Вчерашний снимок").await;
    ctx.mock.take_requests();
    ctx.send(message(GATE_CHAT, 1, OWNER, "/summary")).await;
    ctx.drain_commands().await;
    let prompt_msgs = ctx.mock.requests("sendMessage");
    assert_eq!(prompt_msgs.len(), 1);
    let prompt_text = prompt_msgs[0].fields["text"].as_str().unwrap_or("");
    let prompt_markup = prompt_msgs[0]
        .fields
        .get("reply_markup")
        .map(Value::to_string)
        .unwrap_or_default();
    for needle in ["21:55", "Asia/Yekaterinburg"] {
        assert!(prompt_text.contains(needle), "{needle}: {prompt_text}");
    }
    assert!(!prompt_text.contains("Вчерашний снимок"));
    for needle in ["📖 Показать за вчера", show.as_str(), hide.as_str()] {
        assert!(prompt_markup.contains(needle), "{needle}: {prompt_markup}");
    }

    // Anonymous admin has no personal identity, so the saved summary goes straight to the chat.
    let mut anon_cmd = message(GATE_CHAT, 4, 1_087_968_824, "/summary");
    anon_cmd["sender_chat"] =
        json!({"id": GATE_CHAT, "type": "supergroup", "title": "Summary gate"});
    ctx.mock.take_requests();
    ctx.send(anon_cmd).await;
    ctx.drain_commands().await;
    ctx.state.outbound.drain().await;
    let anon_msgs = ctx.mock.requests("sendMessage");
    assert_eq!(anon_msgs.len(), 1);
    assert!(
        anon_msgs[0]
            .fields
            .get("ephemeral_message_parameters")
            .is_none()
    );
    let anon_text = anon_msgs[0].fields["text"].as_str().unwrap_or("");
    assert!(anon_text.contains("Сводка за вчера"), "{anon_text}");
    assert!(anon_text.contains("Вчерашний снимок"), "{anon_text}");
    let anon_markup = anon_msgs[0]
        .fields
        .get("reply_markup")
        .map(Value::to_string)
        .unwrap_or_default();
    assert!(!anon_markup.contains("sum:"), "{anon_markup}");

    // 2. Foreign click gets an alert without deleting or revealing the summary.
    ctx.mock.take_requests();
    ctx.callback("sum_stranger", STRANGER, &show, panel.clone())
        .await;
    let ack = only_request(&ctx.mock, "answerCallbackQuery");
    assert_eq!(ack.fields["show_alert"], json!(true));
    assert!(!deleted_any());
    assert!(ctx.mock.requests("sendMessage").is_empty());

    // Callback data missing from the panel keyboard is ignored even for the owner.
    let other_date = yesterday - chrono::Days::new(1);
    let other_show = format!("sum:show:{OWNER}:{}", other_date.format("%Y%m%d"));
    let mut stale_panel = panel.clone();
    stale_panel["reply_markup"] = json!({
        "inline_keyboard": [[{"text": "📖 Показать", "callback_data": other_show}]]
    });
    for (id, data) in [("sum_stale_show", &show), ("sum_stale_hide", &hide)] {
        ctx.mock.take_requests();
        ctx.callback(id, OWNER, data, stale_panel.clone()).await;
        let _ = only_request(&ctx.mock, "answerCallbackQuery");
        assert!(!deleted_any());
        assert!(ctx.mock.requests("sendMessage").is_empty());
    }

    // 3. Owner reveals yesterday's summary and shares it with a static header (no countdown).
    ctx.mock.take_requests();
    ctx.callback("sum_owner_show", OWNER, &show, panel.clone())
        .await;
    assert!(deleted_any());
    let summary_msgs = ctx.mock.requests("sendMessage");
    assert_eq!(summary_msgs.len(), 1);
    let summary_text = summary_msgs[0].fields["text"].as_str().unwrap_or("");
    assert!(summary_text.contains("Сводка за вчера"), "{summary_text}");
    assert!(summary_text.contains("Вчерашний снимок"), "{summary_text}");
    let summary_markup = summary_msgs[0]
        .fields
        .get("reply_markup")
        .expect("share markup");
    assert!(summary_markup.to_string().contains("📢 Показать в чат"));
    let share_data = share_callback_data(summary_markup);

    ctx.mock.take_requests();
    ctx.callback("sum_share", OWNER, &share_data, panel.clone())
        .await;
    let public_msgs = ctx.mock.requests("sendMessage");
    assert_eq!(public_msgs.len(), 1);
    let public_text = public_msgs[0].fields["text"].as_str().unwrap_or("");
    assert!(public_text.contains("Сводка за вчера"), "{public_text}");
    assert!(!public_text.contains("через "), "{public_text}");

    // 4. Hiding deletes the gate prompt without sending a summary.
    ctx.mock.take_requests();
    ctx.callback("sum_owner_hide", OWNER, &hide, panel.clone())
        .await;
    assert!(deleted_any());
    assert!(ctx.mock.requests("sendMessage").is_empty());

    // 5. Older summary (3 days ago) shows explicit date instead of "за вчера".
    let older = local_date - chrono::Days::new(3);
    let show_older = format!("sum:show:{OWNER}:{}", older.format("%Y%m%d"));
    save_only(older, "Давний снимок").await;
    ctx.mock.take_requests();
    ctx.send(message(GATE_CHAT, 2, OWNER, "/summary")).await;
    ctx.drain_commands().await;
    let older_msgs = ctx.mock.requests("sendMessage");
    assert_eq!(older_msgs.len(), 1);
    let older_text = older_msgs[0].fields["text"].as_str().unwrap_or("");
    let older_markup = older_msgs[0]
        .fields
        .get("reply_markup")
        .map(Value::to_string)
        .unwrap_or_default();
    assert!(
        older_text.contains("За вчера сохраненной сводки нет"),
        "{older_text}"
    );
    assert!(older_markup.contains(&show_older), "{older_markup}");
    assert!(
        older_markup.contains(&format!("📖 Показать за {}", older.format("%d.%m"))),
        "{older_markup}"
    );

    // 6. Today's summary skips the confirmation gate completely.
    save_only(local_date, "Сегодняшний снимок").await;
    ctx.mock.take_requests();
    ctx.send(message(GATE_CHAT, 3, OWNER, "/summary")).await;
    ctx.drain_commands().await;
    let today_msgs = ctx.mock.requests("sendMessage");
    assert_eq!(today_msgs.len(), 1);
    let today_text = today_msgs[0].fields["text"].as_str().unwrap_or("");
    assert!(today_text.contains("Сводка за сегодня ("), "{today_text}");
    assert!(today_text.contains("Сегодняшний снимок"), "{today_text}");
    assert!(
        today_msgs[0]
            .fields
            .get("reply_markup")
            .map(Value::to_string)
            .unwrap_or_default()
            .contains("sh:")
    );
}

#[tokio::test]
async fn summary_rolling_window_cursor_quiet_skip_and_rollback_e2e() {
    use chrono::{NaiveDate, TimeZone};
    use slovobot_pro::bot::schedulers::run_daily_summary_tick_for_chat;

    const ROLL_CHAT: i64 = -1_009_932_155;
    const ALICE: i64 = 993_2151;
    const BOB: i64 = 993_2152;

    let Some(ctx) = TestContext::new(&[ROLL_CHAT], &[ALICE, BOB]).await else {
        return;
    };
    ctx.enable_all_modules(&[ROLL_CHAT]).await;
    let pool = ctx.state.db.pool();
    sqlx::query(
        "UPDATE chats SET daily_summary_enabled = TRUE, archive_texts = FALSE, \
         daily_summary_last_sent_date = NULL, daily_summary_last_cutoff_at = NULL \
         WHERE chat_id = $1",
    )
    .bind(ROLL_CHAT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO daily_game_settings (chat_id, timezone) VALUES ($1, 'Europe/Moscow') \
         ON CONFLICT (chat_id) DO UPDATE SET timezone = EXCLUDED.timezone",
    )
    .bind(ROLL_CHAT)
    .execute(pool)
    .await
    .unwrap();

    let insert_msg = |mid: i32, uid: i64, ts: chrono::DateTime<Utc>| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "INSERT INTO messages (chat_id, message_id, user_id, text, media_type, analytics_counted, created_at) \
                 VALUES ($1, $2, $3, $4, 'text', TRUE, $5)",
            )
            .bind(ROLL_CHAT)
            .bind(mid)
            .bind(uid)
            .bind(format!("msg {mid}"))
            .bind(ts)
            .execute(&pool)
            .await
            .unwrap();
        }
    };

    // 2 messages just before 2027-01-01 21:55 MSK (18:55 UTC) must be excluded.
    insert_msg(
        1,
        ALICE,
        Utc.with_ymd_and_hms(2027, 1, 1, 18, 50, 0).unwrap(),
    )
    .await;
    insert_msg(2, BOB, Utc.with_ymd_and_hms(2027, 1, 1, 18, 52, 0).unwrap()).await;
    // 3 messages late evening 2027-01-01 22:30 MSK (19:30 UTC) + 3 midday 2027-01-02 14:00 MSK (11:00 UTC) = 6.
    for i in 0..3 {
        insert_msg(
            10 + i,
            if i % 2 == 0 { ALICE } else { BOB },
            Utc.with_ymd_and_hms(2027, 1, 1, 19, 30 + i as u32, 0)
                .unwrap(),
        )
        .await;
        insert_msg(
            20 + i,
            if i % 2 == 0 { BOB } else { ALICE },
            Utc.with_ymd_and_hms(2027, 1, 2, 11, i as u32, 0).unwrap(),
        )
        .await;
    }

    let cutoff_jan2 = Utc.with_ymd_and_hms(2027, 1, 2, 18, 55, 0).unwrap();
    // 1. Transient 502 must roll back both sent date and cutoff cursor.
    ctx.mock.take_requests();
    ctx.mock.enqueue("sendMessage", 502, json!("bad gateway"));
    let _ = run_daily_summary_tick_for_chat(&ctx.bot, &ctx.state, cutoff_jan2, Some(ROLL_CHAT))
        .await
        .unwrap();
    let after_fail: (Option<NaiveDate>, Option<chrono::DateTime<Utc>>) = sqlx::query_as(
        "SELECT daily_summary_last_sent_date, daily_summary_last_cutoff_at FROM chats WHERE chat_id = $1",
    )
    .bind(ROLL_CHAT)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(after_fail, (None, None));

    // 2. Retry succeeds with exact rolling 24h count (6, not 8 and not 3) and Variant 3 layout.
    ctx.mock.take_requests();
    let sent = run_daily_summary_tick_for_chat(&ctx.bot, &ctx.state, cutoff_jan2, Some(ROLL_CHAT))
        .await
        .unwrap();
    assert_eq!(sent, 1);
    let msg_text = only_request(&ctx.mock, "sendMessage").fields["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(msg_text.contains("6 сообщений за сутки"), "{msg_text}");
    assert!(msg_text.contains("<blockquote expandable>"), "{msg_text}");
    assert!(
        msg_text.contains("<i>/summary · /settings</i>"),
        "{msg_text}"
    );

    let after_ok: (Option<NaiveDate>, Option<chrono::DateTime<Utc>>) = sqlx::query_as(
        "SELECT daily_summary_last_sent_date, daily_summary_last_cutoff_at FROM chats WHERE chat_id = $1",
    )
    .bind(ROLL_CHAT)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        after_ok,
        (NaiveDate::from_ymd_opt(2027, 1, 2), Some(cutoff_jan2))
    );

    // 3. Quiet day (2027-01-03) with only 2 messages skips send AND advances cursor.
    insert_msg(
        30,
        ALICE,
        Utc.with_ymd_and_hms(2027, 1, 3, 10, 0, 0).unwrap(),
    )
    .await;
    insert_msg(31, BOB, Utc.with_ymd_and_hms(2027, 1, 3, 10, 5, 0).unwrap()).await;
    let cutoff_jan3 = Utc.with_ymd_and_hms(2027, 1, 3, 18, 55, 0).unwrap();
    ctx.mock.take_requests();
    let sent_quiet =
        run_daily_summary_tick_for_chat(&ctx.bot, &ctx.state, cutoff_jan3, Some(ROLL_CHAT))
            .await
            .unwrap();
    assert_eq!(sent_quiet, 0);
    assert!(ctx.mock.requests("sendMessage").is_empty());
    let after_quiet: (Option<NaiveDate>, Option<chrono::DateTime<Utc>>) = sqlx::query_as(
        "SELECT daily_summary_last_sent_date, daily_summary_last_cutoff_at FROM chats WHERE chat_id = $1",
    )
    .bind(ROLL_CHAT)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        after_quiet,
        (NaiveDate::from_ymd_opt(2027, 1, 3), Some(cutoff_jan3))
    );

    // 4. Next day (2027-01-04) counts strictly its own 5 messages, without leaking the 2 quiet ones.
    for i in 0..5 {
        insert_msg(
            40 + i,
            if i % 2 == 0 { ALICE } else { BOB },
            Utc.with_ymd_and_hms(2027, 1, 4, 12, i as u32, 0).unwrap(),
        )
        .await;
    }
    let cutoff_jan4 = Utc.with_ymd_and_hms(2027, 1, 4, 18, 55, 0).unwrap();
    ctx.mock.take_requests();
    let sent_jan4 =
        run_daily_summary_tick_for_chat(&ctx.bot, &ctx.state, cutoff_jan4, Some(ROLL_CHAT))
            .await
            .unwrap();
    assert_eq!(sent_jan4, 1);
    let jan4_text = only_request(&ctx.mock, "sendMessage").fields["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(jan4_text.contains("5 сообщений за сутки"), "{jan4_text}");
}
