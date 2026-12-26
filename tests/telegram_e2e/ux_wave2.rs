// ВНИМАНИЕ: файл не компилировался (репозитория здесь нет). Сигнатуры взяты из diff,
// main.rs и старых копий auth.rs / webapp/mod.rs / telegram_e2e.rs.
//
// Где тест расходится с текстом задания:
// - bootstrap: в копии кода поле называется `tab`, а не `launch_tab`;
// - DM callback: `cfg:{chat}:clean:cu_60`, потому что `cu_*` обрабатывает раздел clean;
// - `/qs`: 403 подставлен в createNewStickerSet, так как по существующему e2e
//   успешный `/qs` не делает пробного sendMessage в ЛС.
//
// Допущения: `/start cfg_{chat}` делает один getChatMember для админа до проверки бота,
// is_owner_unavailable распознает "bot can't initiate conversation".

#[allow(unused_imports)]
use crate::*;

#[cfg(all(feature = "daily", feature = "miniapp"))]
mod harness {
    use crate::*;
    use slovobot_pro::webapp::auth::hmac_sha256;
    use slovobot_pro::webapp::build_router;
    use slovobot_pro::webapp::middleware::WebAppRuntime;

    const TOKEN: &str = "123456:E2E_TEST_TOKEN";

    pub(super) struct Api {
        base: String,
        client: reqwest::Client,
    }

    impl Api {
        pub(super) async fn start(ctx: &mut TestContext) -> Self {
            let cfg = Arc::make_mut(&mut ctx.state.cfg);
            cfg.telegram.token = TOKEN.to_owned();
            cfg.webapp.enabled = true;
            cfg.webapp.short_name = "app".to_owned();
            cfg.webapp.secret = Some("e2e-miniapp-secret".to_owned());
            let secret = cfg.webapp.effective_secret(&cfg.telegram.token);

            let rt = Arc::new(WebAppRuntime::new(
                ctx.bot.clone(),
                ctx.state.clone(),
                TOKEN.to_owned(),
                secret.clone(),
            ));
            let app = build_router(rt);
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            let client = reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap();
            Self {
                base: format!("http://{address}"),
                client,
            }
        }

        pub(super) async fn call(
            &self,
            method: Method,
            uid: i64,
            path: &str,
            body: Option<Value>,
        ) -> (u16, Value) {
            let mut request = self
                .client
                .request(method, format!("{}{path}", self.base))
                .header(
                    "Authorization",
                    format!("tma {}", sign_init_data(uid, "Tester")),
                );
            if let Some(body) = body {
                request = request
                    .header("content-type", "application/json")
                    .body(body.to_string());
            }
            let response = request.send().await.unwrap();
            let status = response.status().as_u16();
            let text = response.text().await.unwrap();
            (status, serde_json::from_str(&text).unwrap_or(Value::Null))
        }
    }

    fn sign_init_data(uid: i64, name: &str) -> String {
        let now = Utc::now().timestamp();
        let user_json = json!({"id": uid, "first_name": name}).to_string();
        let dcs = format!("auth_date={now}\nuser={user_json}");
        let sk = hmac_sha256(b"WebAppData", TOKEN.as_bytes());
        let hash = hex::encode(hmac_sha256(&sk, dcs.as_bytes()));
        url::form_urlencoded::Serializer::new(String::new())
            .append_pair("auth_date", &now.to_string())
            .append_pair("user", &user_json)
            .append_pair("hash", &hash)
            .finish()
    }
}

#[cfg(feature = "quotes")]
fn callback_datas(request: &CapturedRequest) -> Vec<String> {
    request
        .fields
        .get("reply_markup")
        .and_then(|markup| markup["inline_keyboard"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|button| button["callback_data"].as_str().map(str::to_owned))
        .collect()
}

#[cfg(feature = "quotes")]
fn find_pack_offer(mock: &MockTelegram) -> (CapturedRequest, String) {
    mock.requests("sendMessage")
        .into_iter()
        .find_map(|request| {
            let data = callback_datas(&request)
                .into_iter()
                .find(|data| data.starts_with("qpack:new:"))?;
            Some((request, data))
        })
        .expect("sendMessage with a qpack:new: button")
}

#[cfg(feature = "quotes")]
#[tokio::test]
async fn ux_wave2_quote_settings_patch_keeps_neighbour_fields() {
    use slovobot_pro::db::quotes::{self, QuoteSettingsPatch};

    const GROUP: i64 = -100_978_100;
    let Some(ctx) = TestContext::new(&[GROUP], &[]).await else {
        return;
    };
    let scale = ctx.state.cfg.quotes.default_scale;

    let bubble = QuoteSettingsPatch {
        bubble_style: Some("classic".to_owned()),
        ..QuoteSettingsPatch::default()
    };
    quotes::patch_settings(ctx.pool(), GROUP, scale, &bubble)
        .await
        .unwrap();

    let backdrop = QuoteSettingsPatch {
        backdrop_style: Some("mesh".to_owned()),
        ..QuoteSettingsPatch::default()
    };
    let saved = quotes::patch_settings(ctx.pool(), GROUP, scale, &backdrop)
        .await
        .unwrap();
    assert_eq!(saved.bubble_style, "classic");
    assert_eq!(saved.backdrop_style, "mesh");

    let emoji = QuoteSettingsPatch {
        sticker_emoji: Some("🔥".to_owned()),
        ..QuoteSettingsPatch::default()
    };
    quotes::patch_settings(ctx.pool(), GROUP, scale, &emoji)
        .await
        .unwrap();

    let stored = quotes::get_or_default_settings(ctx.pool(), GROUP, scale)
        .await
        .unwrap();
    assert_eq!(stored.bubble_style, "classic");
    assert_eq!(stored.backdrop_style, "mesh");
    assert_eq!(stored.sticker_emoji, "🔥");
}

#[cfg(all(
    feature = "miniapp",
    feature = "daily",
    feature = "quotes",
    feature = "reputation",
    feature = "challenges"
))]
#[tokio::test]
async fn ux_wave2_miniapp_admin_hub_and_fresh_admin_check() {
    use slovobot_pro::webapp::auth::{LaunchTab, encode_startapp_token};

    const GROUP: i64 = -100_978_110;
    const ADMIN: i64 = 978_110;
    let Some(mut ctx) = TestContext::new(&[GROUP], &[ADMIN]).await else {
        return;
    };
    ctx.enable_all_modules(&[GROUP]).await;
    ctx.mock
        .set_response("getChatMember", member(ADMIN, "administrator"));
    let api = harness::Api::start(&mut ctx).await;
    let secret = ctx
        .state
        .cfg
        .webapp
        .effective_secret(&ctx.state.cfg.telegram.token);

    let token = encode_startapp_token(&secret, GROUP, LaunchTab::Admin);
    let (status, body) = api
        .call(
            Method::GET,
            ADMIN,
            &format!("/api/v1/bootstrap?startapp={token}"),
            None,
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["tab"], "admin", "{body}");

    let admin = format!("/api/v1/chats/{GROUP}/admin");

    let (status, body) = api
        .call(Method::GET, ADMIN, &format!("{admin}/settings"), None)
        .await;
    assert_eq!(status, 200, "{body}");
    assert!(body.get("auto_cleanup_secs").is_some(), "{body}");

    let (status, body) = api
        .call(
            Method::PATCH,
            ADMIN,
            &format!("{admin}/settings"),
            Some(json!({"auto_cleanup_secs": 120, "delete_archive_on_leave": true})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let stored: (i64, bool) = sqlx::query_as(
        "SELECT auto_cleanup_secs::BIGINT, delete_archive_on_leave FROM chats WHERE chat_id = $1",
    )
    .bind(GROUP)
    .fetch_one(ctx.pool())
    .await
    .unwrap();
    assert_eq!(stored, (120, true));

    let (status, body) = api
        .call(
            Method::PATCH,
            ADMIN,
            &format!("{admin}/daily"),
            Some(json!({
                "pool_mode": "active",
                "sticker_enabled": false,
                "pidor_enabled": false,
                "human_enabled": false
            })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["daily_settings"]["pool_mode"], "active");
    assert_eq!(body["daily_settings"]["sticker_enabled"], false);
    assert_eq!(body["daily_settings"]["pidor_enabled"], false);
    assert_eq!(body["daily_settings"]["human_enabled"], false);

    let (status, body) = api
        .call(
            Method::PATCH,
            ADMIN,
            &format!("{admin}/quotes"),
            Some(json!({
                "bubble_style": "classic",
                "backdrop_style": "mesh",
                "include_reply": false
            })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["quote_settings"]["bubble_style"], "classic");
    assert_eq!(body["quote_settings"]["backdrop_style"], "mesh");
    assert_eq!(body["quote_settings"]["include_reply"], false);

    let (status, body) = api
        .call(
            Method::POST,
            ADMIN,
            &format!("{admin}/rep-triggers"),
            Some(json!({"is_emoji": false, "delta": 1, "op": "add", "items": ["красава"]})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert!(
        body["rep_triggers"]["plus_words"]
            .to_string()
            .contains("красава"),
        "{body}"
    );

    let dict = format!("{admin}/words-dict");
    let (status, body) = api
        .call(
            Method::POST,
            ADMIN,
            &dict,
            Some(json!({"category": "slang", "action": "add", "words": ["имба", "база"]})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["affected"], 2);
    let slang = body["word_dicts"]["slang"].to_string();
    assert!(slang.contains("имба") && slang.contains("база"), "{body}");

    let (status, body) = api
        .call(
            Method::POST,
            ADMIN,
            &dict,
            Some(json!({"category": "slang", "action": "del", "words": ["имба", "база"]})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["affected"], 2);

    sqlx::query(
        "INSERT INTO chat_word_dictionaries (chat_id, category, word, added_by)
         SELECT $1, 'slang', 'лимит' || g::TEXT, $2 FROM generate_series(1, 100) AS g",
    )
    .bind(GROUP)
    .bind(ADMIN)
    .execute(ctx.pool())
    .await
    .unwrap();
    let (status, body) = api
        .call(
            Method::POST,
            ADMIN,
            &dict,
            Some(json!({"category": "slang", "action": "add", "words": ["перебор"]})),
        )
        .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["error"], "dict_limit_reached");

    let purge = format!("{admin}/purge-archive");
    let (status, body) = api.call(Method::POST, ADMIN, &purge, Some(json!({}))).await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["error"], "confirm_required");
    let (status, body) = api
        .call(Method::POST, ADMIN, &purge, Some(json!({"confirm": true})))
        .await;
    assert_eq!(status, 200, "{body}");

    // Прогреваем read-кэш, пока пользователь еще админ.
    let (status, body) = api
        .call(
            Method::GET,
            ADMIN,
            &format!("/api/v1/chats/{GROUP}/today"),
            None,
        )
        .await;
    assert_eq!(status, 200, "{body}");

    ctx.mock
        .set_response("getChatMember", member(ADMIN, "member"));
    ctx.mock.take_requests();
    let (status, body) = api
        .call(
            Method::PATCH,
            ADMIN,
            &format!("{admin}/settings"),
            Some(json!({"auto_cleanup_secs": 300})),
        )
        .await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(body["error"], "admin_only");
    assert!(!ctx.mock.requests("getChatMember").is_empty());
    let cleanup: i64 =
        sqlx::query_scalar("SELECT auto_cleanup_secs::BIGINT FROM chats WHERE chat_id = $1")
            .bind(GROUP)
            .fetch_one(ctx.pool())
            .await
            .unwrap();
    assert_eq!(cleanup, 120);
}

#[cfg(all(feature = "quotes", feature = "daily"))]
#[tokio::test]
async fn ux_wave2_dm_permissions_quote_controls_and_day_settings() {
    use slovobot_pro::db::quotes::QuoteSettings;

    const GROUP: i64 = -100_978_120;
    const ADMIN: i64 = 978_120;
    let Some(ctx) = TestContext::new(&[GROUP, ADMIN], &[ADMIN]).await else {
        return;
    };
    ctx.enable_all_modules(&[GROUP]).await;
    sqlx::query("DELETE FROM daily_game_settings WHERE chat_id = $1")
        .bind(GROUP)
        .execute(ctx.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE chats SET auto_cleanup_secs = 90 WHERE chat_id = $1")
        .bind(GROUP)
        .execute(ctx.pool())
        .await
        .unwrap();
    let default_emoji =
        QuoteSettings::default_for(GROUP, ctx.state.cfg.quotes.default_scale).sticker_emoji;

    async fn emoji_of(pool: &PgPool, scope: i64) -> String {
        sqlx::query_scalar("SELECT sticker_emoji FROM quote_settings WHERE scope_id = $1")
            .bind(scope)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    // F04: пользователь админ, а сам бот обычный участник.
    ctx.mock
        .enqueue_ok("getChatMember", member(ADMIN, "administrator"));
    ctx.mock
        .set_response("getChatMember", member(BOT_ID, "member"));
    ctx.send(message(ADMIN, 1, ADMIN, &format!("/start cfg_{GROUP}")))
        .await;
    assert!(
        ctx.mock
            .requests("getChatMember")
            .iter()
            .any(|request| request.fields.get("user_id") == Some(&json!(BOT_ID)))
    );
    let home = only_request(&ctx.mock, "sendMessage");
    let text = home.fields["text"].as_str().unwrap();
    assert!(
        text.contains("<b>Права бота:</b> без прав администратора"),
        "{text}"
    );
    assert!(
        text.contains("У бота нет права «Удаление сообщений»"),
        "{text}"
    );
    ctx.mock.take_requests();

    // F07: пресет и пользовательское значение автоочистки.
    ctx.mock
        .set_response("getChatMember", member(ADMIN, "administrator"));
    let dm_panel = message(ADMIN, 40, BOT_ID, "Настройки");
    ctx.callback(
        "cu60",
        ADMIN,
        &format!("cfg:{GROUP}:clean:cu_60"),
        dm_panel.clone(),
    )
    .await;
    let cleanup: i64 =
        sqlx::query_scalar("SELECT auto_cleanup_secs::BIGINT FROM chats WHERE chat_id = $1")
            .bind(GROUP)
            .fetch_one(ctx.pool())
            .await
            .unwrap();
    assert_eq!(cleanup, 60);
    ctx.mock.take_requests();

    sqlx::query("UPDATE chats SET auto_cleanup_secs = 90 WHERE chat_id = $1")
        .bind(GROUP)
        .execute(ctx.pool())
        .await
        .unwrap();
    ctx.state.auto_cleanup_secs.invalidate(&GROUP);
    ctx.callback(
        "clean",
        ADMIN,
        &format!("cfg:{GROUP}:clean:0"),
        dm_panel.clone(),
    )
    .await;
    let clean = only_request(&ctx.mock, "editMessageText");
    let text = clean.fields["text"].as_str().unwrap();
    assert!(text.contains("90 сек (свое из /cleanup)"), "{text}");
    ctx.mock.take_requests();

    // F08: /qsettings в группе.
    ctx.send(message(GROUP, 2, ADMIN, "/qsettings")).await;
    let buttons = callback_datas(&only_request(&ctx.mock, "sendMessage"));
    for action in ["preview", "reset", "emoji"] {
        assert!(
            buttons.contains(&format!("qset:{GROUP}:{action}")),
            "{action}: {buttons:?}"
        );
    }
    ctx.mock.take_requests();

    let panel = message(GROUP, 41, BOT_ID, "Настройки цитат");
    ctx.callback(
        "qs-emoji",
        ADMIN,
        &format!("qset:{GROUP}:emoji"),
        panel.clone(),
    )
    .await;
    assert_ne!(emoji_of(ctx.pool(), GROUP).await, default_emoji);
    ctx.mock.take_requests();

    ctx.callback(
        "qs-preview",
        ADMIN,
        &format!("qset:{GROUP}:preview"),
        panel.clone(),
    )
    .await;
    assert_eq!(
        only_request(&ctx.mock, "answerCallbackQuery").fields["text"],
        "Пример цитаты отправлен."
    );
    assert_eq!(ctx.mock.requests("sendSticker").len(), 1);
    ctx.mock.take_requests();

    sqlx::query("UPDATE quote_settings SET active_pack_id = 424242 WHERE scope_id = $1")
        .bind(GROUP)
        .execute(ctx.pool())
        .await
        .unwrap();
    ctx.callback("qs-reset", ADMIN, &format!("qset:{GROUP}:reset"), panel)
        .await;
    assert_eq!(emoji_of(ctx.pool(), GROUP).await, default_emoji);
    let kept_pack: Option<i64> =
        sqlx::query_scalar("SELECT active_pack_id FROM quote_settings WHERE scope_id = $1")
            .bind(GROUP)
            .fetch_one(ctx.pool())
            .await
            .unwrap();
    assert_eq!(kept_pack, Some(424242));
    ctx.mock.take_requests();

    // F08: те же кнопки в ЛС.
    ctx.callback(
        "dm-quotes",
        ADMIN,
        &format!("cfg:{GROUP}:quotes:0"),
        dm_panel.clone(),
    )
    .await;
    let buttons = callback_datas(&only_request(&ctx.mock, "editMessageText"));
    for action in ["preview", "reset", "emoji"] {
        assert!(
            buttons.contains(&format!("cfg:{GROUP}:quotes:{action}")),
            "{action}: {buttons:?}"
        );
    }
    ctx.mock.take_requests();

    ctx.callback(
        "dm-emoji",
        ADMIN,
        &format!("cfg:{GROUP}:quotes:emoji"),
        dm_panel.clone(),
    )
    .await;
    assert_ne!(emoji_of(ctx.pool(), GROUP).await, default_emoji);
    ctx.mock.take_requests();

    ctx.callback(
        "dm-preview",
        ADMIN,
        &format!("cfg:{GROUP}:quotes:preview"),
        dm_panel.clone(),
    )
    .await;
    assert_eq!(ctx.mock.requests("sendSticker").len(), 1);
    ctx.mock.take_requests();

    ctx.callback(
        "dm-reset",
        ADMIN,
        &format!("cfg:{GROUP}:quotes:reset"),
        dm_panel,
    )
    .await;
    assert_eq!(emoji_of(ctx.pool(), GROUP).await, default_emoji);
    let kept_pack: Option<i64> =
        sqlx::query_scalar("SELECT active_pack_id FROM quote_settings WHERE scope_id = $1")
            .bind(GROUP)
            .fetch_one(ctx.pool())
            .await
            .unwrap();
    assert_eq!(kept_pack, Some(424242));
    ctx.mock.take_requests();

    // /day_settings с inline-клавиатурой.
    ctx.send(message(GROUP, 3, ADMIN, "/day_settings")).await;
    let sticker_toggle = format!("dset:{GROUP}:sticker");
    let day = only_request(&ctx.mock, "sendMessage");
    assert!(callback_datas(&day).contains(&sticker_toggle));
    ctx.mock.take_requests();

    ctx.callback(
        "day-sticker",
        ADMIN,
        &sticker_toggle,
        message(GROUP, 42, BOT_ID, "Игры дня"),
    )
    .await;
    let enabled: bool =
        sqlx::query_scalar("SELECT sticker_enabled FROM daily_game_settings WHERE chat_id = $1")
            .bind(GROUP)
            .fetch_one(ctx.pool())
            .await
            .unwrap();
    assert!(!enabled);
}

#[cfg(feature = "quotes")]
#[tokio::test]
async fn ux_wave2_pack_creation_flows_and_rename_prompt() {
    const GROUP: i64 = -100_978_130;
    const QS_GROUP: i64 = -100_978_131;
    const ADMIN: i64 = 978_130;
    const QS_ADMIN: i64 = 978_131;
    const PACK: &str = "g100978130_p1_by_e2etestbot";
    const QS_PACK: &str = "g100978131_p1_by_e2etestbot";
    let Some(mut ctx) = TestContext::new(&[GROUP, QS_GROUP], &[ADMIN, QS_ADMIN]).await else {
        return;
    };
    ctx.enable_all_modules(&[GROUP, QS_GROUP]).await;
    ctx.mock
        .set_response("getChatMember", member(ADMIN, "administrator"));

    let pack_set = |name: &str| {
        json!({
            "name": name, "title": "Wave2 pack", "sticker_type": "regular",
            "stickers": [sticker("wave2-pack-sticker", Some(name))]
        })
    };

    // Уникальный id стикера, чтобы не цепляться за голоса прошлых запусков.
    let sticker_id = 500 + (Utc::now().timestamp() % 100_000) as i32;
    let source = message(GROUP, 1, ADMIN, "Цитата для первого пака");
    ctx.send(source.clone()).await;
    let mut quote_sticker = message(GROUP, sticker_id, BOT_ID, "");
    quote_sticker.as_object_mut().unwrap().remove("text");
    quote_sticker["sticker"] = sticker("wave2-quote", None);
    ctx.mock.enqueue_ok("sendSticker", quote_sticker);
    let controls = message(GROUP, 501, BOT_ID, "Управление цитатой");
    ctx.mock.enqueue_ok("sendMessage", controls.clone());
    ctx.send(reply(message(GROUP, 2, ADMIN, "/q"), source))
        .await;
    ctx.drain().await;
    let vote = format!("qt:{sticker_id}:v");
    assert!(
        ctx.mock
            .requests("sendMessage")
            .iter()
            .any(|request| callback_datas(request).contains(&vote))
    );
    ctx.mock.take_requests();

    // F09: голос админа без активного пака.
    ctx.mock
        .enqueue_ok("sendMessage", message(GROUP, 502, BOT_ID, "Приглашение"));
    ctx.callback("vote", ADMIN, &vote, controls).await;
    ctx.drain().await;
    let (offer, create_data) = find_pack_offer(&ctx.mock);
    let offer_text = offer.fields["text"].as_str().unwrap();
    assert!(offer_text.contains("Владельцем стикерпака"), "{offer_text}");
    ctx.mock.take_requests();

    ctx.mock.set_response("getStickerSet", pack_set(PACK));
    ctx.callback(
        "create",
        ADMIN,
        &create_data,
        message(GROUP, 502, BOT_ID, "Приглашение"),
    )
    .await;
    ctx.drain().await;
    let create = only_request(&ctx.mock, "createNewStickerSet");
    assert_eq!(create.fields["user_id"], ADMIN);
    assert_eq!(create.fields["name"], PACK);
    assert!(
        ctx.mock
            .requests("editMessageReplyMarkup")
            .iter()
            .any(|request| {
                request.fields.get("message_id") == Some(&json!(501))
                    && request
                        .fields
                        .get("reply_markup")
                        .is_some_and(|markup| markup.to_string().contains("✅ В паке"))
            })
    );
    ctx.mock.take_requests();

    // F11: переименование через ForceReply.
    let prompt = message(GROUP, 700, BOT_ID, "Новое название?");
    ctx.mock.enqueue_ok("sendMessage", prompt.clone());
    ctx.callback(
        "rename",
        ADMIN,
        &format!("qpack:prompt_ren:{GROUP}"),
        message(GROUP, 503, BOT_ID, "Стикерпаки"),
    )
    .await;
    let asked = only_request(&ctx.mock, "sendMessage");
    assert_eq!(asked.fields["reply_markup"]["force_reply"], true);
    assert_eq!(asked.fields["reply_markup"]["selective"], true);
    ctx.mock.take_requests();

    ctx.send(reply(message(GROUP, 701, ADMIN, "Новое имя пака"), prompt))
        .await;
    ctx.drain().await;
    let rename = only_request(&ctx.mock, "setStickerSetTitle");
    assert_eq!(rename.fields["name"], PACK);
    assert_eq!(rename.fields["title"], "Новое имя пака");
    let title: String =
        sqlx::query_scalar("SELECT pack_title FROM sticker_packs WHERE chat_id = $1")
            .bind(GROUP)
            .fetch_one(ctx.pool())
            .await
            .unwrap();
    assert_eq!(title, "Новое имя пака");
    ctx.mock.take_requests();

    // F10: /qs, когда диалог с админом еще не открыт; fallback на owner_user_id не срабатывает (F09).
    Arc::make_mut(&mut ctx.state.cfg).telegram.owner_user_id = Some(978_199);
    ctx.mock
        .set_response("getChatMember", member(QS_ADMIN, "administrator"));
    let source = message(QS_GROUP, 1, QS_ADMIN, "Цитата до открытия ЛС");
    ctx.send(source.clone()).await;
    ctx.mock.enqueue(
        "createNewStickerSet",
        403,
        json!({
            "ok": false,
            "error_code": 403,
            "description": "Forbidden: bot can't initiate conversation with a user"
        }),
    );
    ctx.send(reply(message(QS_GROUP, 2, QS_ADMIN, "/qs"), source))
        .await;
    ctx.drain().await;
    let first_attempt = only_request(&ctx.mock, "createNewStickerSet");
    assert_eq!(first_attempt.fields["user_id"], QS_ADMIN);
    let (offer, create_data) = find_pack_offer(&ctx.mock);
    let offer_text = offer.fields["text"].as_str().unwrap();
    assert!(offer_text.contains("нажмите /start"), "{offer_text}");
    ctx.mock.take_requests();

    ctx.mock.set_response("getStickerSet", pack_set(QS_PACK));
    ctx.callback(
        "qs-create",
        QS_ADMIN,
        &create_data,
        message(QS_GROUP, 504, BOT_ID, "Приглашение"),
    )
    .await;
    ctx.drain().await;
    let create = only_request(&ctx.mock, "createNewStickerSet");
    assert_eq!(create.fields["user_id"], QS_ADMIN);
    assert_eq!(create.fields["name"], QS_PACK);
    let count: i32 =
        sqlx::query_scalar("SELECT sticker_count FROM sticker_packs WHERE chat_id = $1")
            .bind(QS_GROUP)
            .fetch_one(ctx.pool())
            .await
            .unwrap();
    assert_eq!(count, 1);
}

#[cfg(feature = "challenges")]
#[tokio::test]
async fn ux_wave2_taboo_topics_anonymous_admin_and_batch_dictionary() {
    const GROUP: i64 = -100_978_140;
    const ANON_GROUP: i64 = -100_978_141;
    const ADMIN: i64 = 978_140;
    const SECOND_ADMIN: i64 = 978_141;
    const ANON: i64 = 1_087_968_824;
    let Some(ctx) = TestContext::new(&[GROUP, ANON_GROUP], &[ADMIN, SECOND_ADMIN]).await else {
        return;
    };
    ctx.enable_all_modules(&[GROUP, ANON_GROUP]).await;

    let in_topic = |id: i32, from: i64, text: &str, thread: i32| {
        let mut raw = message(GROUP, id, from, text);
        raw["date"] = json!(Utc::now().timestamp());
        raw["chat"]["is_forum"] = json!(true);
        raw["message_thread_id"] = json!(thread);
        raw["is_topic_message"] = json!(true);
        raw
    };

    // DCT-1: пакетные add и del.
    ctx.mock
        .set_response("getChatMember", member(ADMIN, "administrator"));
    ctx.send(in_topic(1, ADMIN, "/words_dict slang add имба, база", 42))
        .await;
    let added = only_request(&ctx.mock, "sendMessage");
    let text = added.fields["text"].as_str().unwrap();
    assert!(
        text.contains("Добавлено: 2, уже было: 0, пропущено: 0"),
        "{text}"
    );
    ctx.mock.take_requests();

    ctx.mock
        .set_response("getChatMember", member(SECOND_ADMIN, "administrator"));
    ctx.send(in_topic(2, SECOND_ADMIN, "/words_dict slang del имба", 42))
        .await;
    let removed = only_request(&ctx.mock, "sendMessage");
    let text = removed.fields["text"].as_str().unwrap();
    assert!(
        text.contains("Удалено: 1, не найдено: 0, пропущено: 0"),
        "{text}"
    );
    let words: Vec<String> = sqlx::query_scalar(
        "SELECT word FROM chat_word_dictionaries
         WHERE chat_id = $1 AND category = 'slang' ORDER BY word",
    )
    .bind(GROUP)
    .fetch_all(ctx.pool())
    .await
    .unwrap();
    assert_eq!(words, ["база"]);
    ctx.mock.take_requests();

    // TAB-1: раунд действует только в своем топике.
    ctx.send(in_topic(3, ADMIN, "/taboo 24h slang", 42)).await;
    let (round_id, thread): (i64, Option<i32>) = sqlx::query_as(
        "SELECT id, message_thread_id FROM taboo_rounds WHERE chat_id = $1 AND status = 'active'",
    )
    .bind(GROUP)
    .fetch_one(ctx.pool())
    .await
    .unwrap();
    assert_eq!(thread, Some(42));

    let breaks = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(SUM(breaks_count), 0)::BIGINT FROM taboo_participants
             WHERE round_id = $1 AND user_id = $2",
        )
        .bind(round_id)
        .bind(ADMIN)
        .fetch_one(ctx.pool())
        .await
        .unwrap()
    };
    ctx.send(in_topic(4, ADMIN, "это база", 99)).await;
    assert_eq!(breaks().await, 0);
    ctx.send(in_topic(5, ADMIN, "это база", 42)).await;
    assert_eq!(breaks().await, 1);
    ctx.mock.take_requests();

    // Гипотеза 3: анонимный админ не участник.
    let mut anonymous = message(ANON_GROUP, 1, ANON, "/taboo 24h slang");
    anonymous["from"] = json!({
        "id": ANON, "is_bot": true, "first_name": "Group", "username": "GroupAnonymousBot"
    });
    anonymous["sender_chat"] = chat(ANON_GROUP);
    ctx.send(anonymous).await;
    let anon_round: i64 =
        sqlx::query_scalar("SELECT id FROM taboo_rounds WHERE chat_id = $1 AND status = 'active'")
            .bind(ANON_GROUP)
            .fetch_one(ctx.pool())
            .await
            .unwrap();
    let participants = || async {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM taboo_participants WHERE round_id = $1")
            .bind(anon_round)
            .fetch_one(ctx.pool())
            .await
            .unwrap()
    };
    assert_eq!(participants().await, 0);
    ctx.mock.take_requests();

    ctx.callback(
        "anon-join",
        ANON,
        &format!("taboo:{anon_round}:join"),
        message(ANON_GROUP, 50, BOT_ID, "Табу"),
    )
    .await;
    assert_eq!(
        only_request(&ctx.mock, "answerCallbackQuery").fields["text"],
        "Участвовать могут только люди."
    );
    assert_eq!(participants().await, 0);
}

#[cfg(all(feature = "daily", feature = "miniapp"))]
#[tokio::test]
async fn ux_wave2_rejoin_after_unreg_needs_confirmation() {
    const GROUP: i64 = -100_978_150;
    const CHAT_USER: i64 = 978_150;
    const APP_USER: i64 = 978_151;
    let Some(mut ctx) = TestContext::new(&[GROUP], &[CHAT_USER, APP_USER]).await else {
        return;
    };
    ctx.enable_all_modules(&[GROUP]).await;
    sqlx::query("DELETE FROM daily_game_participants WHERE chat_id = $1")
        .bind(GROUP)
        .execute(ctx.pool())
        .await
        .unwrap();
    let api = harness::Api::start(&mut ctx).await;

    async fn participation(pool: &PgPool, chat_id: i64, user_id: i64) -> (bool, bool) {
        sqlx::query_as(
            "SELECT registered, opted_out FROM daily_game_participants
             WHERE chat_id = $1 AND user_id = $2",
        )
        .bind(chat_id)
        .bind(user_id)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    ctx.send(message(GROUP, 1, CHAT_USER, "/unreg")).await;
    assert_eq!(
        participation(ctx.pool(), GROUP, CHAT_USER).await,
        (false, true)
    );
    ctx.mock.take_requests();

    let pool_panel = message(GROUP, 100, BOT_ID, "Pool");
    ctx.callback("first", CHAT_USER, "dg:reg", pool_panel.clone())
        .await;
    let answer = only_request(&ctx.mock, "answerCallbackQuery");
    assert_eq!(answer.fields["show_alert"], true);
    assert!(answer.fields["text"].as_str().unwrap().contains("еще раз"));
    assert_eq!(
        participation(ctx.pool(), GROUP, CHAT_USER).await,
        (false, true)
    );
    ctx.mock.take_requests();

    ctx.callback("second", CHAT_USER, "dg:reg", pool_panel)
        .await;
    assert_eq!(
        participation(ctx.pool(), GROUP, CHAT_USER).await,
        (true, false)
    );
    ctx.mock.take_requests();

    ctx.send(message(GROUP, 2, APP_USER, "/unreg")).await;
    ctx.mock
        .set_response("getChatMember", member(APP_USER, "member"));
    let path = format!("/api/v1/chats/{GROUP}/games/reg");
    let (status, body) = api
        .call(
            Method::POST,
            APP_USER,
            &path,
            Some(json!({"registered": true})),
        )
        .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"], "opted_out_confirm_required");
    assert_eq!(
        participation(ctx.pool(), GROUP, APP_USER).await,
        (false, true)
    );

    let (status, body) = api
        .call(
            Method::POST,
            APP_USER,
            &path,
            Some(json!({"registered": true, "confirm_rejoin": true})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        participation(ctx.pool(), GROUP, APP_USER).await,
        (true, false)
    );
}
