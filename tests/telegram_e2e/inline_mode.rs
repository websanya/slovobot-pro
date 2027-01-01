//! Issue #61: end-to-end tests for inline mode, public media approval/revocation,
//! composite HMAC pagination offsets, DM personal QuotLy stickers, guest isolation,
//! `inline_message_id` callbacks, `chosen_inline_result`, and error resilience.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sqlx::Row;
use teloxide::types::{CallbackQuery, ChosenInlineResult, InlineQuery, Update};

use crate::{BOT_ID, TestContext, handle_callback_query, member, message, reply, user};
use slovobot_pro::bot::inline::{
    InlineRuntimeState, handle_chosen_inline_result, handle_guest_or_unknown_update,
    handle_inline_query, parse_inline_mode,
};

/// Serializes the tests that seed and walk `anek_cache`.
static ANEK_E2E_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn embedded(v: &Value) -> Value {
    if v.is_array() || v.is_object() {
        return v.clone();
    }
    if let Some(s) = v.as_str()
        && let Ok(parsed) = serde_json::from_str::<Value>(s)
    {
        return parsed;
    }
    Value::Null
}

fn as_num(v: &Value) -> i64 {
    if let Some(n) = v.as_i64() {
        return n;
    }
    if let Some(s) = v.as_str() {
        return s.parse::<i64>().unwrap_or(0);
    }
    0
}

fn as_bool_loose(v: &Value) -> bool {
    matches!(v, Value::Bool(true)) || v.as_str() == Some("true")
}

fn deep_find(v: &Value, key: &str) -> Option<Value> {
    match v {
        Value::Object(m) => {
            if let Some(x) = m.get(key) {
                return Some(x.clone());
            }
            for x in m.values() {
                if let Some(r) = deep_find(x, key) {
                    return Some(r);
                }
            }
        }
        Value::Array(a) => {
            for x in a {
                if let Some(r) = deep_find(x, key) {
                    return Some(r);
                }
            }
        }
        _ => {}
    }
    None
}

fn take_fields(ctx: &TestContext, method: &str) -> Vec<Value> {
    ctx.mock
        .take_requests()
        .into_iter()
        .filter(|r| r.method.eq_ignore_ascii_case(method))
        .map(|r| r.fields)
        .collect()
}

fn result_types(res: &Value) -> Vec<String> {
    res.as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|r| r.get("type").and_then(|t| t.as_str()).map(str::to_string))
        .collect()
}

fn result_ids(res: &Value) -> Vec<String> {
    res.as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|r| r.get("id").and_then(|t| t.as_str()).map(str::to_string))
        .collect()
}

fn last_inline_fields(ctx: &TestContext) -> Value {
    let reqs = take_fields(ctx, "answerInlineQuery");
    reqs.into_iter()
        .last()
        .expect("expected at least one answerInlineQuery")
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

async fn ask_inline(
    ctx: &TestContext,
    id: &str,
    from: i64,
    query: &str,
    offset: &str,
    chat_type: Option<&str>,
) {
    let mut payload = json!({
        "id": id,
        "from": user(from),
        "query": query,
        "offset": offset,
    });
    if let Some(ct) = chat_type {
        payload["chat_type"] = json!(ct);
    }
    let q: InlineQuery = serde_json::from_value(payload).expect("deserialize InlineQuery");
    handle_inline_query(ctx.bot.clone(), q, ctx.state.clone())
        .await
        .unwrap();
}

async fn seed_chat(
    ctx: &TestContext,
    chat_id: i64,
    chat_type: &str,
    module_fun: bool,
    module_quotes: bool,
) {
    sqlx::query(
        "INSERT INTO chats (chat_id, chat_type, title, module_fun, module_quotes) \
         VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (chat_id) DO UPDATE SET \
             chat_type = EXCLUDED.chat_type, \
             module_fun = EXCLUDED.module_fun, \
             module_quotes = EXCLUDED.module_quotes, \
             updated_at = NOW()",
    )
    .bind(chat_id)
    .bind(chat_type)
    .bind(format!("Inline E2E {chat_id}"))
    .bind(module_fun)
    .bind(module_quotes)
    .execute(ctx.pool())
    .await
    .unwrap();
    ctx.state.chat_modules.invalidate(&chat_id);
}

async fn seed_user(ctx: &TestContext, user_id: i64) {
    sqlx::query("INSERT INTO users (user_id, first_name) VALUES ($1, $2) ON CONFLICT DO NOTHING")
        .bind(user_id)
        .bind(format!("Tester {user_id}"))
        .execute(ctx.pool())
        .await
        .unwrap();
}

#[allow(clippy::too_many_arguments)]
async fn seed_media(
    ctx: &TestContext,
    kind: &str,
    fuid: &str,
    fid: &str,
    src: i64,
    by: i64,
    status: &str,
    public: bool,
    fmt: Option<&str>,
    emoji: Option<&str>,
    tags: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO media_pool (pool_kind, file_unique_id, file_id, source_chat_id, \
         added_by_user_id, status, inline_public, media_format, emoji, inline_tags) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(kind)
    .bind(fuid)
    .bind(fid)
    .bind(src)
    .bind(by)
    .bind(status)
    .bind(public)
    .bind(fmt)
    .bind(emoji)
    .bind(tags)
    .execute(ctx.pool())
    .await
    .unwrap();
}

async fn public_rows(ctx: &TestContext, fuid: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM media_pool WHERE file_unique_id = $1 AND inline_public = TRUE",
    )
    .bind(fuid)
    .fetch_one(ctx.pool())
    .await
    .unwrap()
}

fn animation_msg(chat_id: i64, id: i32, from: i64, fuid: &str, fid: &str, mime: &str) -> Value {
    json!({
        "message_id": id,
        "date": 1_767_225_600,
        "chat": {"id": chat_id, "type": "supergroup", "title": "Inline E2E"},
        "from": user(from),
        "animation": {
            "file_id": fid,
            "file_unique_id": fuid,
            "width": 320,
            "height": 240,
            "duration": 2,
            "mime_type": mime
        }
    })
}

fn sticker_msg(
    chat_id: i64,
    id: i32,
    from: i64,
    fuid: &str,
    fid: &str,
    emoji: &str,
    set_name: Option<&str>,
) -> Value {
    let mut sticker = json!({
        "file_id": fid,
        "file_unique_id": fuid,
        "type": "regular",
        "width": 512,
        "height": 512,
        "is_animated": false,
        "is_video": false,
        "emoji": emoji
    });
    if let Some(name) = set_name {
        sticker["set_name"] = json!(name);
    }
    json!({
        "message_id": id,
        "date": 1_767_225_600,
        "chat": {"id": chat_id, "type": "supergroup", "title": "Inline E2E"},
        "from": user(from),
        "sticker": sticker
    })
}

fn mock_defaults(ctx: &TestContext) {
    ctx.mock.set_response("answerInlineQuery", json!(true));
    ctx.mock.set_response("answerCallbackQuery", json!(true));
    ctx.mock.set_response("editMessageText", json!(true));
    ctx.mock.set_response(
        "answerGuestQuery",
        json!({"inline_message_id": "guest_inl_e2e"}),
    );
}

#[tokio::test]
async fn inline_migration_0036_defaults_and_gold_pool_isolation() {
    let chat_id = -1009910001_i64;
    let uid = 991001_i64;
    let admin = 991002_i64;
    let Some(mut ctx) = TestContext::new(&[chat_id], &[uid, admin]).await else {
        return;
    };
    mock_defaults(&ctx);
    let mut cfg = (*ctx.state.cfg).clone();
    cfg.storage.gif_pool_scope = "global".to_owned();
    cfg.storage.media_pool_scope = "global".to_owned();
    cfg.telegram.inline_publish_chat_ids = vec![chat_id];
    ctx.state.cfg = Arc::new(cfg);

    seed_user(&ctx, uid).await;
    seed_user(&ctx, admin).await;
    seed_chat(&ctx, chat_id, "supergroup", true, true).await;

    // Default columns after migration 0036: approved rows stay inline_public = FALSE.
    sqlx::query(
        "INSERT INTO media_pool (pool_kind, file_unique_id, file_id, source_chat_id, added_by_user_id, status) \
         VALUES ('gif', 'inl_e2e_def_gif', 'fid_def_gif', $1, $2, 'approved'), \
                ('sticker', 'inl_e2e_def_stk', 'fid_def_stk', $1, $2, 'approved')",
    )
    .bind(chat_id)
    .bind(uid)
    .execute(ctx.pool())
    .await
    .unwrap();

    let row = sqlx::query(
        "SELECT inline_public, media_format, emoji, inline_tags, inline_approved_by, inline_approved_at \
         FROM media_pool WHERE file_unique_id = 'inl_e2e_def_gif'",
    )
    .fetch_one(ctx.pool())
    .await
    .unwrap();
    assert!(!row.get::<bool, _>("inline_public"));
    assert!(row.get::<Option<String>, _>("media_format").is_none());
    assert!(row.get::<Option<String>, _>("emoji").is_none());
    assert!(row.get::<Option<String>, _>("inline_tags").is_none());
    assert!(row.get::<Option<i64>, _>("inline_approved_by").is_none());
    assert!(
        row.get::<Option<chrono::DateTime<chrono::Utc>>, _>("inline_approved_at")
            .is_none()
    );

    // Even with global pool scopes, inline_public=FALSE rows are never served
    // (query with a unique tag to stay isolated from parallel E2E tests).
    ctx.mock.take_requests();
    ask_inline(&ctx, "mig_gif", uid, "gif zzz_mig_0036", "", Some("group")).await;
    let res = embedded(&last_inline_fields(&ctx)["results"]);
    assert_eq!(result_types(&res), vec!["article"]);

    ctx.mock.take_requests();
    ask_inline(&ctx, "mig_stk", uid, "sticker zzz_mig_0036", "", None).await;
    let res = embedded(&last_inline_fields(&ctx)["results"]);
    assert_eq!(result_types(&res), vec!["article"]);

    // Gold Pool sticker cannot be published to global inline.
    let pack_id: i64 = sqlx::query_scalar(
        "INSERT INTO sticker_packs (chat_id, owner_user_id, pack_name, pack_title, pack_index) \
         VALUES ($1, $2, 'inl_e2e_gold_pack', 'Gold Pack E2E', 1) RETURNING id",
    )
    .bind(chat_id)
    .bind(admin)
    .fetch_one(ctx.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO sticker_pack_items (pack_id, sticker_file_id, sticker_file_unique_id) \
         VALUES ($1, 'fid_gold_e2e', 'inl_e2e_gold_uid')",
    )
    .bind(pack_id)
    .execute(ctx.pool())
    .await
    .unwrap();

    ctx.mock
        .enqueue_ok("getChatMember", member(admin, "administrator"));
    ctx.send(reply(
        message(chat_id, 11, admin, "/sticker pub золото"),
        sticker_msg(
            chat_id,
            10,
            uid,
            "inl_e2e_gold_uid",
            "fid_gold_e2e",
            "🏆",
            Some("inl_e2e_gold_pack"),
        ),
    ))
    .await;
    assert_eq!(public_rows(&ctx, "inl_e2e_gold_uid").await, 0);

    // Group /gif command continues working with its own pool.
    ctx.mock.take_requests();
    ctx.send(message(chat_id, 12, uid, "/gif")).await;
    assert!(!ctx.mock.requests("sendAnimation").is_empty());

    // F4: replying `/sticker pub` to a bot-authored sticker not present in `bot_sent_media`
    // (for example, a /q render) must be rejected so Gold Pool quotes cannot leak to inline.
    ctx.mock
        .enqueue_ok("getChatMember", member(admin, "administrator"));
    ctx.send(reply(
        message(chat_id, 14, admin, "/sticker pub бот_цитата"),
        sticker_msg(
            chat_id,
            13,
            BOT_ID,
            "inl_e2e_bot_q_uid",
            "fid_bot_q_e2e",
            "💬",
            None,
        ),
    ))
    .await;
    assert_eq!(public_rows(&ctx, "inl_e2e_bot_q_uid").await, 0);
}

#[tokio::test]
async fn inline_admin_pub_unpub_formats_dedup_and_fail_closed() {
    let chat_a = -1009910002_i64;
    let chat_b = -1009910003_i64;
    let admin = 991010_i64;
    let member_uid = 991011_i64;
    let owner = 991012_i64;
    let Some(mut ctx) = TestContext::new(&[chat_a, chat_b], &[admin, member_uid, owner]).await
    else {
        return;
    };
    mock_defaults(&ctx);
    let mut cfg = (*ctx.state.cfg).clone();
    cfg.telegram.owner_user_id = Some(owner);
    cfg.telegram.inline_publish_chat_ids = vec![chat_a];
    ctx.state.cfg = Arc::new(cfg);

    for u in [admin, member_uid, owner] {
        seed_user(&ctx, u).await;
    }
    seed_chat(&ctx, chat_a, "supergroup", true, false).await;
    seed_chat(&ctx, chat_b, "group", true, false).await;

    // Non-admin /gif pub is rejected (fail-closed).
    ctx.mock
        .enqueue_ok("getChatMember", member(member_uid, "member"));
    ctx.send(reply(
        message(chat_a, 21, member_uid, "/gif pub кот_e2e_t2"),
        animation_msg(
            chat_a,
            20,
            member_uid,
            "inl_e2e_fail_gif",
            "fid_fg",
            "image/gif",
        ),
    ))
    .await;
    assert_eq!(public_rows(&ctx, "inl_e2e_fail_gif").await, 0);

    // getChatMember 500 error also fails closed.
    ctx.mock
        .enqueue_error("getChatMember", 500, "Internal Server Error");
    ctx.send(reply(
        message(chat_a, 23, admin, "/gif pub кот_e2e_t2"),
        animation_msg(chat_a, 22, admin, "inl_e2e_err_gif", "fid_eg", "image/gif"),
    ))
    .await;
    assert_eq!(public_rows(&ctx, "inl_e2e_err_gif").await, 0);

    // Fresh admin publishes image/gif in chat_a, duplicate row in chat_b, and video/mp4.
    ctx.mock
        .enqueue_ok("getChatMember", member(admin, "administrator"));
    ctx.send(reply(
        message(chat_a, 25, admin, "/gif pub кот_e2e_t2 мем"),
        animation_msg(
            chat_a,
            24,
            admin,
            "inl_e2e_gif_dup",
            "fid_gif_a",
            "image/gif",
        ),
    ))
    .await;
    seed_media(
        &ctx,
        "gif",
        "inl_e2e_gif_dup",
        "fid_gif_b",
        chat_b,
        admin,
        "approved",
        true,
        Some("gif"),
        None,
        Some("кот_e2e_t2 мем"),
    )
    .await;
    ctx.mock
        .enqueue_ok("getChatMember", member(admin, "administrator"));
    ctx.send(reply(
        message(chat_a, 27, admin, "/gif pub кот_e2e_t2 видео"),
        animation_msg(
            chat_a,
            26,
            admin,
            "inl_e2e_mp4_uid",
            "fid_mp4_1",
            "video/mp4",
        ),
    ))
    .await;

    ctx.mock.take_requests();
    ask_inline(&ctx, "fmt_gif", member_uid, "gif кот_e2e_t2", "", None).await;
    let res = embedded(&last_inline_fields(&ctx)["results"]);
    let types = result_types(&res);
    assert_eq!(
        res.as_array().unwrap().len(),
        2,
        "expected deduped gif + mpeg4_gif: {res:?}"
    );
    assert!(types.contains(&"gif".to_owned()));
    assert!(types.contains(&"mpeg4_gif".to_owned()));

    // Fresh admin publishes sticker with emoji + Cyrillic tag.
    ctx.mock
        .enqueue_ok("getChatMember", member(admin, "administrator"));
    ctx.send(reply(
        message(chat_a, 29, admin, "/sticker pub реакция_e2e_t2 веселый"),
        sticker_msg(chat_a, 28, admin, "inl_e2e_stk_1", "fid_stk_1", "😂", None),
    ))
    .await;
    ctx.mock.take_requests();
    ask_inline(
        &ctx,
        "fmt_stk_emoji",
        member_uid,
        "sticker 😂 реакция_e2e_t2",
        "",
        Some("sender"),
    )
    .await;
    let res = embedded(&last_inline_fields(&ctx)["results"]);
    assert_eq!(result_types(&res), vec!["sticker"]);

    ctx.mock.take_requests();
    ask_inline(
        &ctx,
        "fmt_stk_words",
        member_uid,
        "стикер реакция_e2e_t2 веселый",
        "",
        None,
    )
    .await;
    let res = embedded(&last_inline_fields(&ctx)["results"]);
    assert_eq!(result_types(&res), vec!["sticker"]);

    // /sticker unpub revokes immediately and flushes cache.
    ctx.mock
        .enqueue_ok("getChatMember", member(admin, "administrator"));
    ctx.send(reply(
        message(chat_a, 31, admin, "/sticker unpub"),
        sticker_msg(chat_a, 28, admin, "inl_e2e_stk_1", "fid_stk_1", "😂", None),
    ))
    .await;
    assert_eq!(public_rows(&ctx, "inl_e2e_stk_1").await, 0);
    ctx.mock.take_requests();
    ask_inline(
        &ctx,
        "fmt_stk_after",
        member_uid,
        "sticker 😂 реакция_e2e_t2",
        "",
        None,
    )
    .await;
    let res = embedded(&last_inline_fields(&ctx)["results"]);
    assert_eq!(result_types(&res), vec!["article"]);

    // Owner DM unpub revokes ALL duplicate rows sharing file_unique_id.
    ctx.send(message(owner, 32, owner, "/gif unpub inl_e2e_gif_dup"))
        .await;
    assert_eq!(public_rows(&ctx, "inl_e2e_gif_dup").await, 0);
}

#[tokio::test]
async fn inline_pagination_offsets_empty_state_and_anek_no_http() {
    let chat_id = -1009910004_i64;
    let uid = 991020_i64;
    let other = 991021_i64;
    let Some(mut ctx) = TestContext::new(&[chat_id], &[uid, other]).await else {
        return;
    };
    let _serial = ANEK_E2E_LOCK.lock().await;
    mock_defaults(&ctx);
    let hits = count_anekdot_http(&mut ctx).await;
    seed_user(&ctx, uid).await;
    seed_user(&ctx, other).await;
    seed_chat(&ctx, chat_id, "supergroup", true, false).await;
    clear_jokes(&ctx, "inl_e2e_p3_").await;

    // Empty query even with empty pools returns inline_help button + article.
    ctx.mock.take_requests();
    ask_inline(&ctx, "p3_empty", uid, "", "", None).await;
    let fields = last_inline_fields(&ctx);
    assert_eq!(
        embedded(&fields["button"])["start_parameter"].as_str(),
        Some("inline_help")
    );
    assert!(!embedded(&fields["results"]).as_array().unwrap().is_empty());

    // 25 public GIFs -> 2 pages without duplicates.
    // F1 regression: do NOT invalidate cache after empty query; short preview (6+1)
    // must not poison the full 20-item page cache key!
    for i in 0..25 {
        seed_media(
            &ctx,
            "gif",
            &format!("inl_e2e_pg_gif_{i}"),
            &format!("fid_pg_gif_{i}"),
            chat_id,
            uid,
            "approved",
            true,
            Some("gif"),
            None,
            Some("пагинация_e2e_t3"),
        )
        .await;
    }
    ctx.mock.take_requests();
    ask_inline(&ctx, "p3_empty_before_full", uid, "", "", None).await;
    ctx.mock.take_requests();
    ask_inline(&ctx, "p3_g1", uid, "gif пагинация_e2e_t3", "", None).await;
    let f1 = last_inline_fields(&ctx);
    let page1 = result_ids(&embedded(&f1["results"]));
    let next = f1["next_offset"].as_str().unwrap_or("").to_owned();
    assert_eq!(page1.len(), 20);
    assert!(!next.is_empty());
    assert!(next.len() <= 64);

    ctx.mock.take_requests();
    ask_inline(&ctx, "p3_g2", uid, "gif пагинация_e2e_t3", &next, None).await;
    let f2 = last_inline_fields(&ctx);
    let page2 = result_ids(&embedded(&f2["results"]));
    assert_eq!(page2.len(), 5);
    for id in &page2 {
        assert!(!page1.contains(id), "duplicate id across pages: {id}");
    }

    // Foreign user, different query, and expired/garbage offset all return [].
    ctx.mock.take_requests();
    ask_inline(
        &ctx,
        "p3_foreign",
        other,
        "gif пагинация_e2e_t3",
        &next,
        None,
    )
    .await;
    assert!(
        embedded(&last_inline_fields(&ctx)["results"])
            .as_array()
            .unwrap()
            .is_empty()
    );

    ctx.mock.take_requests();
    ask_inline(&ctx, "p3_diff_q", uid, "gif другое", &next, None).await;
    assert!(
        embedded(&last_inline_fields(&ctx)["results"])
            .as_array()
            .unwrap()
            .is_empty()
    );

    let secret = inline_offset_secret();
    let expired = slovobot_pro::bot::inline::encode_inline_offset(
        &secret,
        uid as u64,
        &parse_inline_mode("gif пагинация_e2e_t3"),
        1,
        1,
        now_unix() - 700,
    );
    ctx.mock.take_requests();
    ask_inline(&ctx, "p3_exp", uid, "gif пагинация_e2e_t3", &expired, None).await;
    assert!(
        embedded(&last_inline_fields(&ctx)["results"])
            .as_array()
            .unwrap()
            .is_empty()
    );

    // 20 jokes in anek_cache -> 2 pages + zero HTTP requests to anekdot_base_url.
    for i in 0..20 {
        sqlx::query(
            "INSERT INTO anek_cache (category, content_hash, body) \
             VALUES ('random', $1, $2)",
        )
        .bind(format!("inl_e2e_p3_{i}"))
        .bind(format!("Тестовый анекдот пагинация_e2e_t3 номер {i}"))
        .execute(ctx.pool())
        .await
        .unwrap();
    }
    ctx.mock.take_requests();
    ask_inline(&ctx, "p3_a1", uid, "anek пагинация_e2e_t3", "", None).await;
    let raw_reqs = ctx.mock.take_requests();
    assert!(
        raw_reqs
            .iter()
            .all(|r| r.method.eq_ignore_ascii_case("answerInlineQuery")),
        "inline anek must not call external HTTP scraper: {:?}",
        raw_reqs.iter().map(|r| &r.method).collect::<Vec<_>>()
    );
    let a1 = raw_reqs.into_iter().last().unwrap().fields;
    let a_ids_1 = result_ids(&embedded(&a1["results"]));
    let a_next = a1["next_offset"].as_str().unwrap_or("").to_owned();
    assert_eq!(a_ids_1.len(), 15);
    assert!(!a_next.is_empty());

    ctx.mock.take_requests();
    ask_inline(&ctx, "p3_a2", uid, "anek пагинация_e2e_t3", &a_next, None).await;
    let a_ids_2 = result_ids(&embedded(&last_inline_fields(&ctx)["results"]));
    assert_eq!(a_ids_2.len(), 5);
    for id in &a_ids_2 {
        assert!(!a_ids_1.contains(id));
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    clear_jokes(&ctx, "inl_e2e_p3_").await;
}

#[tokio::test]
async fn inline_personal_quotes_dm_sticker_and_privacy() {
    let group = -1009910005_i64;
    let owner = 991030_i64;
    let other = 991031_i64;
    let Some(ctx) = TestContext::new(&[group, owner], &[owner, other]).await else {
        return;
    };
    mock_defaults(&ctx);
    ctx.mock.set_response(
        "sendSticker",
        json!({
            "message_id": 500,
            "date": 1_767_225_600,
            "chat": {"id": owner, "type": "private", "first_name": "Tester"},
            "from": user(BOT_ID),
            "sticker": {
                "file_id": "sticker_dm_fid_e2e",
                "file_unique_id": "sticker_dm_uid_e2e",
                "type": "regular",
                "width": 512,
                "height": 512,
                "is_animated": false,
                "is_video": false
            }
        }),
    );
    seed_user(&ctx, owner).await;
    seed_user(&ctx, other).await;
    seed_chat(&ctx, group, "supergroup", true, true).await;
    seed_chat(&ctx, owner, "private", false, true).await;

    // Group counters before inline queries (must remain unchanged).
    sqlx::query("INSERT INTO user_chat_counters (chat_id, user_id, msg_count) VALUES ($1, $2, 7)")
        .bind(group)
        .bind(owner)
        .execute(ctx.pool())
        .await
        .unwrap();

    // q <script>&"текст escapes HTML, is_personal=true, cache_time=0.
    ctx.mock.take_requests();
    ask_inline(
        &ctx,
        "pq_html",
        owner,
        "q <script>&\"текст",
        "",
        Some("channel"),
    )
    .await;
    let f = last_inline_fields(&ctx);
    assert!(as_bool_loose(&f["is_personal"]));
    assert_eq!(as_num(&f["cache_time"]), 0);
    let results = embedded(&f["results"]);
    let msg_html = results[0]["input_message_content"]["message_text"]
        .as_str()
        .unwrap_or("");
    assert!(msg_html.contains("&lt;script&gt;&amp;"));
    assert!(!msg_html.contains("<script>"));

    // qst привет does NOT render/sendSticker on keystroke; returns HTML fallback + qinline_ button.
    ctx.mock.take_requests();
    ask_inline(&ctx, "pq_qst_miss", owner, "qst привет", "", None).await;
    assert!(ctx.mock.requests("sendSticker").is_empty());
    let f = last_inline_fields(&ctx);
    let start_param = embedded(&f["button"])["start_parameter"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    assert!(start_param.starts_with("qinline_"));

    // Foreign /start qinline_<token> and expired token are rejected with 0 sendSticker.
    ctx.mock.take_requests();
    ctx.send(message(other, 40, other, &format!("/start {start_param}")))
        .await;
    assert!(ctx.mock.requests("sendSticker").is_empty());

    ctx.mock.take_requests();
    ctx.send(message(owner, 41, owner, "/start qinline_deadbeefdeadbeef"))
        .await;
    assert!(ctx.mock.requests("sendSticker").is_empty());

    // Valid owner /start qinline_<token> renders WebP sticker to DM and caches file_id.
    ctx.mock.take_requests();
    ctx.send(message(owner, 42, owner, &format!("/start {start_param}")))
        .await;
    let stickers = take_fields(&ctx, "sendSticker");
    assert_eq!(stickers.len(), 1);
    assert_eq!(as_num(&stickers[0]["chat_id"]), owner);
    let swi = deep_find(&stickers[0], "switch_inline_query")
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    assert!(swi.starts_with("qst:"));

    // Owner gets CachedSticker via qst:<token> and qst привет; other user does NOT.
    ctx.mock.take_requests();
    ask_inline(&ctx, "pq_qst_tok_ok", owner, &swi, "", None).await;
    assert_eq!(
        result_types(&embedded(&last_inline_fields(&ctx)["results"])),
        vec!["sticker"]
    );

    ctx.mock.take_requests();
    ask_inline(&ctx, "pq_qst_txt_ok", owner, "qst привет", "", None).await;
    assert_eq!(
        result_types(&embedded(&last_inline_fields(&ctx)["results"])),
        vec!["sticker"]
    );

    ctx.mock.take_requests();
    ask_inline(&ctx, "pq_qst_tok_deny", other, &swi, "", None).await;
    assert_ne!(
        result_types(&embedded(&last_inline_fields(&ctx)["results"])),
        vec!["sticker"]
    );

    // Explicit DM `/q мой текст` also creates and caches a personal quote sticker.
    ctx.mock.take_requests();
    ctx.send(message(owner, 43, owner, "/q мой текст")).await;
    assert_eq!(ctx.mock.requests("sendSticker").len(), 1);
    ctx.mock.take_requests();
    ask_inline(&ctx, "pq_dm_q", owner, "qst мой текст", "", None).await;
    assert_eq!(
        result_types(&embedded(&last_inline_fields(&ctx)["results"])),
        vec!["sticker"]
    );

    // Group counter remained untouched by inline queries.
    let count: i64 = sqlx::query_scalar(
        "SELECT msg_count FROM user_chat_counters WHERE chat_id = $1 AND user_id = $2",
    )
    .bind(group)
    .bind(owner)
    .fetch_one(ctx.pool())
    .await
    .unwrap();
    assert_eq!(count, 7);
}

#[tokio::test]
async fn inline_callback_guest_chosen_and_resilience() {
    let chat_id = -1009910006_i64;
    let owner = 991040_i64;
    let other = 991041_i64;
    let Some(ctx) = TestContext::new(&[chat_id], &[owner, other]).await else {
        return;
    };
    mock_defaults(&ctx);
    seed_user(&ctx, owner).await;
    seed_user(&ctx, other).await;
    seed_chat(&ctx, chat_id, "supergroup", true, false).await;

    // Inline callback without `message` (regular_message == None) is safely acknowledged
    // without touching group state or editing messages until signed actions exist (F6).
    ctx.mock.take_requests();
    let owner_cb: CallbackQuery = serde_json::from_value(json!({
        "id": "cb_inl_ok",
        "from": user(owner),
        "chat_instance": "ci_inl",
        "inline_message_id": "IMI_E2E_1",
        "data": format!("inl:info:{owner}")
    }))
    .unwrap();
    handle_callback_query(ctx.bot.clone(), owner_cb, ctx.state.clone())
        .await
        .unwrap();
    assert_eq!(ctx.mock.requests("answerCallbackQuery").len(), 1);
    assert!(ctx.mock.requests("editMessageText").is_empty());

    // Foreign user inline callback is also cleanly acknowledged without edits.
    ctx.mock.take_requests();
    let other_cb: CallbackQuery = serde_json::from_value(json!({
        "id": "cb_inl_deny",
        "from": user(other),
        "chat_instance": "ci_inl",
        "inline_message_id": "IMI_E2E_2",
        "data": format!("inl:info:{owner}")
    }))
    .unwrap();
    handle_callback_query(ctx.bot.clone(), other_cb, ctx.state.clone())
        .await
        .unwrap();
    assert_eq!(ctx.mock.requests("answerCallbackQuery").len(), 1);
    assert!(ctx.mock.requests("editMessageText").is_empty());

    // Unknown guest update (poll_answer) is silently ignored.
    ctx.mock.take_requests();
    let upd: Update = serde_json::from_value(json!({
        "update_id": 991040001,
        "poll_answer": {
            "poll_id": "poll_e2e_1",
            "user": user(other),
            "option_ids": [0]
        }
    }))
    .unwrap();
    handle_guest_or_unknown_update(ctx.bot.clone(), upd, ctx.state.clone())
        .await
        .unwrap();
    assert!(ctx.mock.requests("answerGuestQuery").is_empty());
    assert!(ctx.mock.requests("answerInlineQuery").is_empty());

    // chosen_inline_result increments inline_chosen_total.
    let before = ctx
        .state
        .metrics
        .inline_chosen_total
        .load(Ordering::Relaxed);
    let chosen: ChosenInlineResult = serde_json::from_value(json!({
        "result_id": "gif_1",
        "from": user(other),
        "query": "gif"
    }))
    .unwrap();
    handle_chosen_inline_result(ctx.bot.clone(), chosen, ctx.state.clone())
        .await
        .unwrap();
    let after = ctx
        .state
        .metrics
        .inline_chosen_total
        .load(Ordering::Relaxed);
    assert_eq!(after, before + 1);

    // HTTP 429 and closed pool degrade gracefully without panicking (F5: distinct uncached query).
    ctx.mock
        .enqueue_error("answerInlineQuery", 429, "Too Many Requests: retry after 1");
    ask_inline(&ctx, "res_429", owner, "gif тест_429", "", None).await;

    ctx.pool().close().await;
    ctx.mock.take_requests();
    ask_inline(&ctx, "res_closed", owner, "gif ошибка_бд_closed", "", None).await;
    let err_fields = last_inline_fields(&ctx);
    assert_eq!(as_num(&err_fields["cache_time"]), 0);
    let err_ids = result_ids(&embedded(&err_fields["results"]));
    assert!(
        err_ids.iter().any(|id| id.starts_with("err_")),
        "expected err_* fallback article on closed pool, got: {err_ids:?}"
    );
}

#[tokio::test]
async fn inline_publish_trust_gate_allowlist_owner_and_migration() {
    let chat_empty = -1009910010_i64;
    let chat_listed = -1009910011_i64;
    let chat_unlisted = -1009910012_i64;
    let old_group = -55100991_i64;
    let migrated_sgrp = -1009910013_i64;
    let admin = 991050_i64;
    let owner = 991051_i64;

    let Some(mut ctx) = TestContext::new(
        &[
            chat_empty,
            chat_listed,
            chat_unlisted,
            old_group,
            migrated_sgrp,
        ],
        &[admin, owner],
    )
    .await
    else {
        return;
    };
    mock_defaults(&ctx);
    seed_user(&ctx, admin).await;
    seed_user(&ctx, owner).await;
    for &chat_id in &[
        chat_empty,
        chat_listed,
        chat_unlisted,
        old_group,
        migrated_sgrp,
    ] {
        seed_chat(&ctx, chat_id, "supergroup", true, true).await;
    }

    // Кулдауны в ноль, чтобы подряд идущие команды не уперлись в задержки.
    {
        let mut cfg = (*ctx.state.cfg).clone();
        cfg.cooldowns.user_secs = 0;
        cfg.cooldowns.global_secs = 0;
        cfg.telegram.inline_publish_chat_ids = Vec::new();
        cfg.telegram.owner_user_id = Some(owner);
        ctx.state.cfg = Arc::new(cfg);
    }

    // Случай 1: пустой allowlist. Обычный админ отклоняется, владелец проходит.
    // getChatMember ставим в очередь перед каждым групповым publish-вызовом:
    // админ-проверка свежая и не кэшируется.
    ctx.mock.take_requests();
    ctx.mock
        .enqueue_ok("getChatMember", member(admin, "administrator"));
    let cmd = reply(
        message(chat_empty, 991_101, admin, "/gif pub trust_empty_g"),
        animation_msg(
            chat_empty,
            991_001,
            admin,
            "inl_tg_e1",
            "fid_e1",
            "video/mp4",
        ),
    );
    ctx.send(cmd).await;
    ctx.drain().await;
    assert_eq!(public_rows(&ctx, "inl_tg_e1").await, 0);
    let reqs = ctx.mock.take_requests();
    assert!(
        reqs.iter().any(|r| {
            r.method.eq_ignore_ascii_case("sendMessage")
                && r.fields["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("inline_publish_chat_ids"))
        }),
        "empty allowlist must deny /gif pub for a regular admin"
    );

    ctx.mock.take_requests();
    ctx.mock
        .enqueue_ok("getChatMember", member(admin, "administrator"));
    let cmd = reply(
        message(chat_empty, 991_102, admin, "/sticker pub trust_empty_s"),
        sticker_msg(
            chat_empty,
            991_002,
            admin,
            "inl_tg_e2",
            "fid_e2",
            "😀",
            Some("e2e_set"),
        ),
    );
    ctx.send(cmd).await;
    ctx.drain().await;
    assert_eq!(public_rows(&ctx, "inl_tg_e2").await, 0);
    let reqs = ctx.mock.take_requests();
    assert!(
        reqs.iter().any(|r| {
            r.method.eq_ignore_ascii_case("sendMessage")
                && r.fields["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("inline_publish_chat_ids"))
        }),
        "empty allowlist must deny /sticker pub for a regular admin"
    );

    // Владелец проходит даже при пустом allowlist.
    ctx.mock.take_requests();
    ctx.mock
        .enqueue_ok("getChatMember", member(owner, "administrator"));
    let cmd = reply(
        message(chat_empty, 991_103, owner, "/gif pub trust_owner_g"),
        animation_msg(
            chat_empty,
            991_003,
            owner,
            "inl_tg_o1",
            "fid_o1",
            "video/mp4",
        ),
    );
    ctx.send(cmd).await;
    ctx.drain().await;
    assert_eq!(public_rows(&ctx, "inl_tg_o1").await, 1);
    let reqs = ctx.mock.take_requests();
    assert!(
        !reqs.iter().any(|r| {
            r.method.eq_ignore_ascii_case("sendMessage")
                && r.fields["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("inline_publish_chat_ids"))
        }),
        "owner must pass even with an empty allowlist"
    );

    // Случай 2: чат в allowlist, обычный админ проходит.
    {
        let mut cfg = (*ctx.state.cfg).clone();
        cfg.telegram.inline_publish_chat_ids = vec![chat_listed, old_group];
        ctx.state.cfg = Arc::new(cfg);
    }

    ctx.mock.take_requests();
    ctx.mock
        .enqueue_ok("getChatMember", member(admin, "administrator"));
    let cmd = reply(
        message(chat_listed, 991_104, admin, "/gif pub trust_listed_g"),
        animation_msg(
            chat_listed,
            991_004,
            admin,
            "inl_tg_l1",
            "fid_l1",
            "video/mp4",
        ),
    );
    ctx.send(cmd).await;
    ctx.drain().await;
    assert_eq!(public_rows(&ctx, "inl_tg_l1").await, 1);

    ctx.mock.take_requests();
    ctx.mock
        .enqueue_ok("getChatMember", member(admin, "administrator"));
    let cmd = reply(
        message(chat_listed, 991_105, admin, "/sticker pub trust_listed_s"),
        sticker_msg(
            chat_listed,
            991_005,
            admin,
            "inl_tg_l2",
            "fid_l2",
            "🚀",
            Some("e2e_set"),
        ),
    );
    ctx.send(cmd).await;
    ctx.drain().await;
    assert_eq!(public_rows(&ctx, "inl_tg_l2").await, 1);

    // Случай 3: chat_unlisted не в allowlist, обычный админ отклоняется.
    ctx.mock.take_requests();
    ctx.mock
        .enqueue_ok("getChatMember", member(admin, "administrator"));
    let cmd = reply(
        message(chat_unlisted, 991_106, admin, "/gif pub trust_unlisted_g"),
        animation_msg(
            chat_unlisted,
            991_006,
            admin,
            "inl_tg_u1",
            "fid_u1",
            "video/mp4",
        ),
    );
    ctx.send(cmd).await;
    ctx.drain().await;
    assert_eq!(public_rows(&ctx, "inl_tg_u1").await, 0);
    let reqs = ctx.mock.take_requests();
    assert!(
        reqs.iter().any(|r| {
            r.method.eq_ignore_ascii_case("sendMessage")
                && r.fields["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("inline_publish_chat_ids"))
        }),
        "unlisted chat must deny /gif pub for a regular admin"
    );

    ctx.mock.take_requests();
    ctx.mock
        .enqueue_ok("getChatMember", member(admin, "administrator"));
    let cmd = reply(
        message(
            chat_unlisted,
            991_107,
            admin,
            "/sticker pub trust_unlisted_s",
        ),
        sticker_msg(
            chat_unlisted,
            991_007,
            admin,
            "inl_tg_u2",
            "fid_u2",
            "🎯",
            Some("e2e_set"),
        ),
    );
    ctx.send(cmd).await;
    ctx.drain().await;
    assert_eq!(public_rows(&ctx, "inl_tg_u2").await, 0);
    let reqs = ctx.mock.take_requests();
    assert!(
        reqs.iter().any(|r| {
            r.method.eq_ignore_ascii_case("sendMessage")
                && r.fields["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("inline_publish_chat_ids"))
        }),
        "unlisted chat must deny /sticker pub for a regular admin"
    );

    // Случай 4: мигрированная супергруппа проходит через chat_migrations,
    // потому что старый id чата есть в allowlist.
    sqlx::query("DELETE FROM chat_migrations WHERE old_chat_id = $1")
        .bind(old_group)
        .execute(ctx.state.db.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO chat_migrations (old_chat_id, new_chat_id) VALUES ($1, $2)")
        .bind(old_group)
        .bind(migrated_sgrp)
        .execute(ctx.state.db.pool())
        .await
        .unwrap();

    ctx.mock.take_requests();
    ctx.mock
        .enqueue_ok("getChatMember", member(admin, "administrator"));
    let cmd = reply(
        message(migrated_sgrp, 991_108, admin, "/gif pub trust_mig_g"),
        animation_msg(
            migrated_sgrp,
            991_008,
            admin,
            "inl_tg_m1",
            "fid_m1",
            "video/mp4",
        ),
    );
    ctx.send(cmd).await;
    ctx.drain().await;
    assert_eq!(public_rows(&ctx, "inl_tg_m1").await, 1);
}

fn inline_offset_secret() -> [u8; 32] {
    let mut h = <sha2::Sha256 as sha2::Digest>::new();
    sha2::Digest::update(&mut h, b"slovobot-inline-offset-v1:");
    sha2::Digest::update(&mut h, b"test-token");
    let digest = sha2::Digest::finalize(h);
    let mut arr = [0_u8; 32];
    arr.copy_from_slice(&digest);
    arr
}

async fn clear_jokes(ctx: &TestContext, prefix: &str) {
    sqlx::query("DELETE FROM anek_cache WHERE starts_with(content_hash, $1)")
        .bind(prefix)
        .execute(ctx.pool())
        .await
        .unwrap();
}

async fn insert_joke(ctx: &TestContext, category: &str, hash: &str, body: &str) {
    sqlx::query("INSERT INTO anek_cache (category, content_hash, body) VALUES ($1, $2, $3)")
        .bind(category)
        .bind(hash)
        .bind(body)
        .execute(ctx.pool())
        .await
        .unwrap();
}

async fn seed_jokes(ctx: &TestContext, prefix: &str, marker: &str, count: usize) {
    clear_jokes(ctx, prefix).await;
    for i in 0..count {
        insert_joke(
            ctx,
            "random",
            &format!("{prefix}{i}"),
            &format!("Тестовый анекдот {marker}_{i:02} для инлайна"),
        )
        .await;
    }
}

/// Points the anekdot source at a local server that counts connections and answers
/// HTTP 500. Inline mode must never reach it.
async fn count_anekdot_http(ctx: &mut TestContext) -> Arc<AtomicUsize> {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let counter_url = format!("http://{}", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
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
    ctx.state.anekdot_base_url = counter_url.into();
    hits
}

/// Opens a fresh rate-limit window. The token matches `inline_offset_secret`, so
/// offsets signed before a reset stay valid after it.
fn reset_inline_state(ctx: &mut TestContext) {
    ctx.state.inline_state = Arc::new(InlineRuntimeState::new("test-token"));
}

/// Follows `next_offset` from `start_offset` to the end and returns the fields of
/// every answer. Fails if the bot makes any request other than `answerInlineQuery`.
async fn walk_inline_pages(
    ctx: &mut TestContext,
    id_prefix: &str,
    from: i64,
    query: &str,
    start_offset: &str,
) -> Vec<Value> {
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM anek_cache")
        .fetch_one(ctx.pool())
        .await
        .unwrap();
    let max_pages = ((total / 15) + 16).max(64) as usize;
    let mut pages = Vec::new();
    let mut offset = start_offset.to_owned();
    for page in 0..max_pages {
        // The limiter allows 25 requests per window.
        if page.is_multiple_of(20) {
            reset_inline_state(ctx);
        }
        ctx.mock.take_requests();
        ask_inline(
            ctx,
            &format!("{id_prefix}_{page}"),
            from,
            query,
            &offset,
            None,
        )
        .await;
        let reqs = ctx.mock.take_requests();
        assert!(
            reqs.iter()
                .all(|r| r.method.eq_ignore_ascii_case("answerInlineQuery")),
            "inline jokes must not trigger external HTTP calls: {:?}",
            reqs.iter().map(|r| &r.method).collect::<Vec<_>>()
        );
        let fields = reqs
            .into_iter()
            .next_back()
            .expect("expected answerInlineQuery")
            .fields;
        assert_zero_cache_time(&fields);
        assert!(as_bool_loose(&fields["is_personal"]));
        offset = fields["next_offset"].as_str().unwrap_or("").to_owned();
        assert!(offset.len() <= 64, "offset too long: {offset}");
        pages.push(fields);
        if offset.is_empty() {
            return pages;
        }
    }
    panic!("inline pagination did not finish within {max_pages} pages");
}

/// Every joke page except the last one is full, whatever other rows the table holds.
fn assert_joke_page_sizes(pages: &[Value]) {
    let (last, full) = pages.split_last().expect("expected at least one page");
    for page in full {
        assert_eq!(result_ids(&embedded(&page["results"])).len(), 15);
    }
    assert!(result_ids(&embedded(&last["results"])).len() <= 15);
}

fn assert_zero_cache_time(fields: &Value) {
    assert!(!fields["cache_time"].is_null(), "cache_time must be set");
    assert_eq!(as_num(&fields["cache_time"]), 0);
}

/// Result ids never repeat, and each seeded joke is served exactly once.
fn assert_jokes_served_once(pages: &[Value], marker: &str, count: usize) {
    let mut seen = std::collections::HashSet::new();
    let mut results = Vec::new();
    for page in pages {
        let res = embedded(&page["results"]);
        for id in result_ids(&res) {
            assert!(seen.insert(id.clone()), "duplicate id across pages: {id}");
        }
        results.extend(res.as_array().cloned().unwrap_or_default());
    }
    for i in 0..count {
        let needle = format!("{marker}_{i:02}");
        let hits = results
            .iter()
            .filter(|r| r.to_string().contains(&needle))
            .count();
        assert_eq!(hits, 1, "joke {needle} must be served exactly once");
    }
}

fn message_texts(fields: &Value) -> Vec<String> {
    embedded(&fields["results"])
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|r| r["input_message_content"]["message_text"].to_string())
        .collect()
}

/// Turns a media message fixture into a private chat message.
fn in_dm(mut msg: Value, user_id: i64) -> Value {
    msg["chat"] = json!({"id": user_id, "type": "private", "first_name": "Tester"});
    msg
}

fn sent_text_contains(ctx: &TestContext, needle: &str) -> bool {
    take_fields(ctx, "sendMessage")
        .iter()
        .any(|f| f["text"].as_str().is_some_and(|t| t.contains(needle)))
}

async fn public_row_meta(ctx: &TestContext, fuid: &str) -> (i64, Option<i64>, Option<String>) {
    let row = sqlx::query(
        "SELECT source_chat_id, inline_approved_by, inline_tags FROM media_pool \
         WHERE file_unique_id = $1 AND inline_public = TRUE",
    )
    .bind(fuid)
    .fetch_one(ctx.pool())
    .await
    .unwrap();
    (
        row.get("source_chat_id"),
        row.get("inline_approved_by"),
        row.get("inline_tags"),
    )
}

#[tokio::test]
async fn inline_empty_query_jokes_paginate_without_duplicates() {
    let uid = 991_060_i64;
    let prefix = "inl_e2e_p7_";
    let marker = "пустой_e2e_t7";
    let Some(mut ctx) = TestContext::new(&[uid], &[uid]).await else {
        return;
    };
    let _serial = ANEK_E2E_LOCK.lock().await;
    mock_defaults(&ctx);
    let hits = count_anekdot_http(&mut ctx).await;
    seed_user(&ctx, uid).await;
    seed_jokes(&ctx, prefix, marker, 10).await;

    let pages = walk_inline_pages(&mut ctx, "p7_empty", uid, "", "").await;
    clear_jokes(&ctx, prefix).await;
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // Page 1 is the help article plus 4 jokes. Parallel tests may add public media,
    // so only articles are counted.
    let first = &pages[0];
    assert_zero_cache_time(first);
    assert_eq!(
        embedded(&first["button"])["start_parameter"].as_str(),
        Some("inline_help")
    );
    let articles = result_types(&embedded(&first["results"]))
        .iter()
        .filter(|t| t.as_str() == "article")
        .count();
    assert_eq!(articles, 5, "expected inline_help and 4 jokes");
    let next = first["next_offset"].as_str().unwrap_or("");
    assert!(!next.is_empty());
    assert!(next.len() <= 64);

    // Later pages hold only jokes. Unique ids also prove that help is not repeated.
    assert!(pages.len() >= 2);
    for page in &pages[1..] {
        let res = embedded(&page["results"]);
        assert!(result_types(&res).iter().all(|t| t == "article"));
        assert!(result_ids(&res).iter().all(|id| !id.contains("help")));
    }
    assert_joke_page_sizes(&pages[1..]);
    assert_jokes_served_once(&pages, marker, 10);
}

#[tokio::test]
async fn inline_bare_anek_paginates_and_shuffles_between_queries() {
    let uid = 991_061_i64;
    let prefix = "inl_e2e_p8_";
    let marker = "голый_e2e_t8";
    let Some(mut ctx) = TestContext::new(&[uid], &[uid]).await else {
        return;
    };
    let _serial = ANEK_E2E_LOCK.lock().await;
    mock_defaults(&ctx);
    let hits = count_anekdot_http(&mut ctx).await;
    seed_user(&ctx, uid).await;
    seed_jokes(&ctx, prefix, marker, 20).await;

    let pages = walk_inline_pages(&mut ctx, "p8_bare", uid, "anek", "").await;

    reset_inline_state(&mut ctx);

    let mut orders = std::collections::HashSet::from([message_texts(&pages[0])]);
    for attempt in 0..4 {
        ctx.mock.take_requests();
        ask_inline(&ctx, &format!("p8_ord_{attempt}"), uid, "anek", "", None).await;
        orders.insert(message_texts(&last_inline_fields(&ctx)));
        if orders.len() > 1 {
            break;
        }
    }

    // Zero seed, zero id, tampered and garbage offsets must all return [].
    let next = pages[0]["next_offset"].as_str().unwrap_or("").to_owned();
    assert!(!next.is_empty());
    let signed = |c2: i64| {
        slovobot_pro::bot::inline::encode_inline_offset(
            &inline_offset_secret(),
            uid as u64,
            &parse_inline_mode("anek"),
            i64::MIN,
            c2,
            now_unix(),
        )
    };
    let zero_seed = signed(1);
    let zero_id = signed(1_i64 << 32);
    let mut tampered = next.clone();
    tampered.replace_range(0..1, if next.starts_with('A') { "B" } else { "A" });
    let mut rejected = Vec::new();
    for (name, offset) in [
        ("zero_seed", zero_seed.as_str()),
        ("zero_id", zero_id.as_str()),
        ("tampered", tampered.as_str()),
        ("garbage", "not-an-offset"),
    ] {
        ctx.mock.take_requests();
        ask_inline(&ctx, &format!("p8_{name}"), uid, "anek", offset, None).await;
        rejected.push((name, last_inline_fields(&ctx)));
    }
    // Control: the same signature with a valid seed and id is accepted.
    let valid = signed((1_i64 << 32) | 1);
    ctx.mock.take_requests();
    ask_inline(&ctx, "p8_valid", uid, "anek", &valid, None).await;
    let accepted = last_inline_fields(&ctx);
    clear_jokes(&ctx, prefix).await;

    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert!(pages.len() >= 2);
    assert_joke_page_sizes(&pages);
    assert_jokes_served_once(&pages, marker, 20);
    assert!(orders.len() > 1, "bare anek must reshuffle between queries");
    assert_eq!(result_ids(&embedded(&accepted["results"])).len(), 15);
    for (name, fields) in &rejected {
        let res = embedded(&fields["results"]);
        assert!(
            res.as_array().is_some_and(|a| a.is_empty()),
            "{name} offset must return []: {res:?}"
        );
        assert_zero_cache_time(fields);
        assert!(as_bool_loose(&fields["is_personal"]));
    }
}

#[tokio::test]
async fn inline_bare_anek_has_no_duplicates_after_inserts_between_pages() {
    let uid = 991_063_i64;
    let prefix = "inl_e2e_p10_";
    let marker = "вставка_e2e_t10";
    let Some(mut ctx) = TestContext::new(&[uid], &[uid]).await else {
        return;
    };
    let _serial = ANEK_E2E_LOCK.lock().await;
    mock_defaults(&ctx);
    let hits = count_anekdot_http(&mut ctx).await;
    seed_user(&ctx, uid).await;
    seed_jokes(&ctx, prefix, marker, 20).await;

    reset_inline_state(&mut ctx);
    ctx.mock.take_requests();
    ask_inline(&ctx, "p10_first", uid, "anek", "", None).await;
    let first = last_inline_fields(&ctx);
    let next = first["next_offset"].as_str().unwrap_or("").to_owned();
    assert!(!next.is_empty());

    // Ten rows, so some of them land before the cursor and would shift an OFFSET.
    for i in 0..10 {
        insert_joke(
            &ctx,
            "random",
            &format!("{prefix}new_{i}"),
            &format!("Новый анекдот {i} появился между страницами"),
        )
        .await;
    }
    let mut pages = vec![first];
    pages.extend(walk_inline_pages(&mut ctx, "p10_rest", uid, "anek", &next).await);
    clear_jokes(&ctx, prefix).await;

    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert_joke_page_sizes(&pages);
    assert_jokes_served_once(&pages, marker, 20);
}

#[tokio::test]
async fn inline_bare_anek_serves_only_the_newest_duplicate() {
    let uid = 991_064_i64;
    let prefix = "inl_e2e_p11_";
    let marker = "дубль_e2e_t11";
    let Some(mut ctx) = TestContext::new(&[uid], &[uid]).await else {
        return;
    };
    let _serial = ANEK_E2E_LOCK.lock().await;
    mock_defaults(&ctx);
    let hits = count_anekdot_http(&mut ctx).await;
    seed_user(&ctx, uid).await;
    clear_jokes(&ctx, prefix).await;
    for (category, version) in [("old", "старая"), ("random", "новая")] {
        for i in 0..20 {
            insert_joke(
                &ctx,
                category,
                &format!("{prefix}{i}"),
                &format!("Анекдот {marker}_{version}_{i:02} для инлайна"),
            )
            .await;
        }
    }

    let pages = walk_inline_pages(&mut ctx, "p11_dup", uid, "anek", "").await;
    clear_jokes(&ctx, prefix).await;

    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert_joke_page_sizes(&pages);
    assert_jokes_served_once(&pages, &format!("{marker}_новая"), 20);
    let stale = format!("{marker}_старая");
    for page in &pages {
        assert!(!embedded(&page["results"]).to_string().contains(&stale));
    }
}

/// Order of the marked jokes for a seed. Rows of parallel tests are filtered out.
async fn seeded_order(ctx: &TestContext, seed: i64, marker: &str) -> Vec<String> {
    let mut after = None;
    let mut bodies = Vec::new();
    loop {
        let rows = slovobot_pro::db::anek::read_inline_aneks_seeded(ctx.pool(), seed, after, 20)
            .await
            .unwrap();
        let Some(last) = rows.last() else {
            return bodies;
        };
        after = Some((last.sort_hash, last.id));
        bodies.extend(
            rows.into_iter()
                .map(|row| row.body)
                .filter(|body| body.contains(marker)),
        );
    }
}

#[tokio::test]
async fn inline_seeded_aneks_order_depends_on_seed() {
    let uid = 991_062_i64;
    let prefix = "inl_e2e_p9_";
    let marker = "сид_e2e_t9";
    let Some(ctx) = TestContext::new(&[uid], &[uid]).await else {
        return;
    };
    let _serial = ANEK_E2E_LOCK.lock().await;
    seed_jokes(&ctx, prefix, marker, 20).await;
    let first = seeded_order(&ctx, 1, marker).await;
    let first_again = seeded_order(&ctx, 1, marker).await;
    let second = seeded_order(&ctx, 2, marker).await;

    // Out-of-range arguments return an empty page even though rows exist.
    let mut out_of_range = Vec::new();
    for (seed, after, limit) in [
        (0, None, 20),
        (slovobot_pro::db::anek::MAX_ANEK_SEED + 1, None, 20),
        (1, None, 0),
        (1, None, slovobot_pro::db::anek::MAX_INLINE_ANEK_LIMIT + 1),
        (1, Some((i64::MIN, 0)), 20),
    ] {
        out_of_range.extend(
            slovobot_pro::db::anek::read_inline_aneks_seeded(ctx.pool(), seed, after, limit)
                .await
                .unwrap(),
        );
    }
    clear_jokes(&ctx, prefix).await;

    assert_eq!(first.len(), 20);
    assert_eq!(second.len(), 20);
    assert_eq!(first, first_again, "same seed must keep the order");
    // The hashes and seeds are fixed, so this comparison is deterministic.
    assert_ne!(first, second, "seeds must change the order");
    assert!(out_of_range.is_empty());
}

/// Removes everything the owner DM test creates, including rows with
/// source_chat_id = 0 that are not tied to a test chat.
async fn clear_dm_fixtures(ctx: &TestContext) {
    for sql in [
        "DELETE FROM sticker_pack_items WHERE starts_with(sticker_file_unique_id, $1) \
         OR pack_id IN (SELECT id FROM sticker_packs WHERE starts_with(pack_name, $1))",
        "DELETE FROM sticker_packs WHERE starts_with(pack_name, $1)",
        "DELETE FROM bot_sent_media WHERE media_id IN \
         (SELECT id FROM media_pool WHERE starts_with(file_unique_id, $1))",
        "DELETE FROM media_pool WHERE starts_with(file_unique_id, $1)",
    ] {
        sqlx::query(sql)
            .bind("inl_e2e_dm_")
            .execute(ctx.pool())
            .await
            .unwrap();
    }
}

/// `source_chat_id` of every pool row with this file, public or not.
async fn pool_sources(ctx: &TestContext, fuid: &str) -> Vec<i64> {
    sqlx::query_scalar(
        "SELECT source_chat_id FROM media_pool WHERE file_unique_id = $1 ORDER BY id",
    )
    .bind(fuid)
    .fetch_all(ctx.pool())
    .await
    .unwrap()
}

#[tokio::test]
async fn inline_owner_dm_reply_pub_unpub_and_guards() {
    let group = -1009910020_i64;
    let owner = 991_070_i64;
    let stranger = 991_071_i64;
    let Some(mut ctx) = TestContext::new(&[group, owner, stranger], &[owner, stranger]).await
    else {
        return;
    };
    mock_defaults(&ctx);
    let mut cfg = (*ctx.state.cfg).clone();
    cfg.cooldowns.user_secs = 0;
    cfg.cooldowns.global_secs = 0;
    cfg.telegram.owner_user_id = Some(owner);
    cfg.telegram.inline_publish_chat_ids = Vec::new();
    ctx.state.cfg = Arc::new(cfg);
    seed_user(&ctx, owner).await;
    seed_user(&ctx, stranger).await;
    seed_chat(&ctx, group, "supergroup", true, true).await;
    clear_dm_fixtures(&ctx).await;

    let gif = |from: i64, fuid: &str| {
        in_dm(
            animation_msg(from, 50, from, fuid, "fid_dm_gif", "video/mp4"),
            from,
        )
    };
    let sticker = |from: i64, fuid: &str| {
        in_dm(
            sticker_msg(owner, 51, from, fuid, "fid_dm_stk", "🦊", None),
            owner,
        )
    };

    // A non-owner cannot publish from DM.
    ctx.send(reply(
        message(stranger, 60, stranger, "/gif pub чужой_dm_t9"),
        gif(stranger, "inl_e2e_dm_foreign"),
    ))
    .await;
    ctx.drain().await;
    assert_eq!(public_rows(&ctx, "inl_e2e_dm_foreign").await, 0);

    // Without a reply or an id the owner gets a hint.
    ctx.mock.take_requests();
    ctx.send(message(owner, 61, owner, "/gif pub")).await;
    ctx.drain().await;
    assert!(sent_text_contains(
        &ctx,
        "/gif unpub &lt;file_unique_id&gt;"
    ));

    // The owner publishes a GIF and a sticker without exposing the DM chat id.
    ctx.send(reply(
        message(owner, 62, owner, "/gif pub кот_dm_t9"),
        gif(owner, "inl_e2e_dm_gif"),
    ))
    .await;
    ctx.send(reply(
        message(owner, 63, owner, "/sticker pub лиса_dm_t9"),
        sticker(owner, "inl_e2e_dm_stk"),
    ))
    .await;
    ctx.drain().await;
    for (fuid, tag) in [
        ("inl_e2e_dm_gif", "кот_dm_t9"),
        ("inl_e2e_dm_stk", "лиса_dm_t9"),
    ] {
        assert_eq!(public_rows(&ctx, fuid).await, 1);
        let (source_chat_id, approved_by, tags) = public_row_meta(&ctx, fuid).await;
        assert_eq!(source_chat_id, 0);
        assert_eq!(approved_by, Some(owner));
        assert!(tags.is_some_and(|t| t.contains(tag)));
    }
    ctx.mock.take_requests();
    ask_inline(&ctx, "dm_gif_on", stranger, "gif кот_dm_t9", "", None).await;
    assert_eq!(
        result_types(&embedded(&last_inline_fields(&ctx)["results"])),
        vec!["mpeg4_gif"]
    );

    // A Gold Pool sticker stays blocked even for the owner.
    let pack_id: i64 = sqlx::query_scalar(
        "INSERT INTO sticker_packs (chat_id, owner_user_id, pack_name, pack_title, pack_index) \
         VALUES ($1, $2, 'inl_e2e_dm_gold_pack', 'Gold Pack DM E2E', 1) RETURNING id",
    )
    .bind(group)
    .bind(owner)
    .fetch_one(ctx.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO sticker_pack_items (pack_id, sticker_file_id, sticker_file_unique_id) \
         VALUES ($1, 'fid_dm_gold', 'inl_e2e_dm_gold')",
    )
    .bind(pack_id)
    .execute(ctx.pool())
    .await
    .unwrap();
    ctx.mock.take_requests();
    ctx.send(reply(
        message(owner, 64, owner, "/sticker pub золото_dm_t9"),
        sticker(owner, "inl_e2e_dm_gold"),
    ))
    .await;
    ctx.drain().await;
    assert_eq!(public_rows(&ctx, "inl_e2e_dm_gold").await, 0);
    assert!(sent_text_contains(&ctx, "Стикер из стикерпака чата"));

    // A raw bot /q render without a bot_sent_media row is rejected.
    ctx.send(reply(
        message(owner, 65, owner, "/sticker pub цитата_dm_t9"),
        sticker(BOT_ID, "inl_e2e_dm_bot_q"),
    ))
    .await;
    ctx.drain().await;
    assert_eq!(public_rows(&ctx, "inl_e2e_dm_bot_q").await, 0);

    // A reply with /gif unpub revokes only that GIF and flushes the cache.
    ctx.send(reply(
        message(owner, 66, owner, "/gif unpub"),
        gif(owner, "inl_e2e_dm_gif"),
    ))
    .await;
    ctx.drain().await;
    assert_eq!(public_rows(&ctx, "inl_e2e_dm_gif").await, 0);
    assert_eq!(public_rows(&ctx, "inl_e2e_dm_stk").await, 1);
    ctx.mock.take_requests();
    ask_inline(&ctx, "dm_gif_off", stranger, "gif кот_dm_t9", "", None).await;
    assert_eq!(
        result_types(&embedded(&last_inline_fields(&ctx)["results"])),
        vec!["article"]
    );

    for (fuid, status) in [
        ("inl_e2e_dm_sent", "approved"),
        ("inl_e2e_dm_known", "approved"),
        ("inl_e2e_dm_banned", "banned"),
    ] {
        seed_media(
            &ctx,
            "gif",
            fuid,
            &format!("fid_{fuid}"),
            group,
            owner,
            status,
            false,
            Some("mpeg4_gif"),
            None,
            None,
        )
        .await;
    }

    // Bot renders hidden behind a forward or via_bot, pack stickers known only by
    // set name, and banned media are all rejected with the matching reason.
    let mut forwarded = sticker(owner, "inl_e2e_dm_fwd");
    forwarded["forward_origin"] = json!({
        "type": "user",
        "date": 1_767_225_600,
        "sender_user": user(BOT_ID)
    });
    let mut via_bot = sticker(owner, "inl_e2e_dm_via");
    via_bot["via_bot"] = user(BOT_ID);
    let named = in_dm(
        sticker_msg(
            owner,
            51,
            owner,
            "inl_e2e_dm_named",
            "fid_dm_named",
            "🏆",
            Some("INL_E2E_DM_GOLD_PACK"),
        ),
        owner,
    );
    let not_found = "Не удалось найти медиа в пуле";
    let rejected = [
        (
            "/sticker pub форвард_dm_t9",
            forwarded,
            "inl_e2e_dm_fwd",
            not_found,
        ),
        (
            "/sticker pub инлайн_dm_t9",
            via_bot,
            "inl_e2e_dm_via",
            not_found,
        ),
        (
            "/sticker pub набор_dm_t9",
            named,
            "inl_e2e_dm_named",
            "Стикер из стикерпака чата",
        ),
        (
            "/gif pub бан_dm_t9",
            gif(owner, "inl_e2e_dm_banned"),
            "inl_e2e_dm_banned",
            "скрыто модерацией",
        ),
    ];
    for (id, (command, replied, fuid, reason)) in (70..).zip(rejected) {
        ctx.mock.take_requests();
        ctx.send(reply(message(owner, id, owner, command), replied))
            .await;
        ctx.drain().await;
        assert_eq!(public_rows(&ctx, fuid).await, 0, "{fuid}");
        assert!(sent_text_contains(&ctx, reason), "{fuid}");
    }
    assert_eq!(pool_sources(&ctx, "inl_e2e_dm_banned").await, vec![group]);

    // A bot-sent GIF resolves through bot_sent_media and keeps its group provenance.
    let sent_id: i64 =
        sqlx::query_scalar("SELECT id FROM media_pool WHERE file_unique_id = 'inl_e2e_dm_sent'")
            .fetch_one(ctx.pool())
            .await
            .unwrap();
    slovobot_pro::db::media_pool::record_bot_sent_media(ctx.pool(), owner, 52, sent_id)
        .await
        .unwrap();
    let bot_gif = in_dm(
        animation_msg(
            owner,
            52,
            BOT_ID,
            "inl_e2e_dm_sent",
            "fid_inl_e2e_dm_sent",
            "video/mp4",
        ),
        owner,
    );
    ctx.send(reply(
        message(owner, 80, owner, "/gif pub бот_dm_t9"),
        bot_gif,
    ))
    .await;
    // A GIF already known from the group is published without a sentinel duplicate.
    ctx.send(reply(
        message(owner, 81, owner, "/gif pub знакомый_dm_t9"),
        gif(owner, "inl_e2e_dm_known"),
    ))
    .await;
    ctx.drain().await;
    for fuid in ["inl_e2e_dm_sent", "inl_e2e_dm_known"] {
        assert_eq!(public_rows(&ctx, fuid).await, 1, "{fuid}");
        assert_eq!(pool_sources(&ctx, fuid).await, vec![group], "{fuid}");
    }

    // A non-owner cannot publish stickers from DM either.
    let foreign_sticker = in_dm(
        sticker_msg(
            stranger,
            53,
            stranger,
            "inl_e2e_dm_foreign_stk",
            "fid_dm_foreign_stk",
            "🦝",
            None,
        ),
        stranger,
    );
    ctx.send(reply(
        message(stranger, 82, stranger, "/sticker pub чужой_dm_t9"),
        foreign_sticker,
    ))
    .await;
    // The owner revokes the sticker by reply.
    ctx.send(reply(
        message(owner, 83, owner, "/sticker unpub"),
        sticker(owner, "inl_e2e_dm_stk"),
    ))
    .await;
    ctx.drain().await;
    assert_eq!(public_rows(&ctx, "inl_e2e_dm_foreign_stk").await, 0);
    assert_eq!(public_rows(&ctx, "inl_e2e_dm_stk").await, 0);

    // Inline and forwarded copies of bot media can be revoked without a bot_sent_media row.
    for (msg_id, fuid, field, value) in [
        (84, "inl_e2e_dm_unpub_via", "via_bot", user(BOT_ID)),
        (
            85,
            "inl_e2e_dm_unpub_fwd",
            "forward_origin",
            json!({
                "type": "user",
                "date": 1_767_225_600,
                "sender_user": user(BOT_ID),
            }),
        ),
    ] {
        seed_media(
            &ctx,
            "gif",
            fuid,
            &format!("fid_{fuid}"),
            group,
            owner,
            "approved",
            true,
            Some("mpeg4_gif"),
            None,
            None,
        )
        .await;
        assert_eq!(public_rows(&ctx, fuid).await, 1, "{field}: precondition");
        let mut copy = gif(owner, fuid);
        copy[field] = value;
        ctx.mock.take_requests();
        ctx.send(reply(message(owner, msg_id, owner, "/gif unpub"), copy))
            .await;
        ctx.drain().await;
        assert_eq!(public_rows(&ctx, fuid).await, 0, "{field}: must be revoked");
        assert!(sent_text_contains(
            &ctx,
            "Разрешение на внешнюю inline-выдачу отозвано."
        ));
    }

    clear_dm_fixtures(&ctx).await;
}
