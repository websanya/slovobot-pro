//! Issue #61: end-to-end tests for inline mode, public media approval/revocation,
//! composite HMAC pagination offsets, DM personal QuotLy stickers, guest isolation,
//! `inline_message_id` callbacks, `chosen_inline_result`, and error resilience.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sqlx::Row;
use teloxide::types::{CallbackQuery, ChosenInlineResult, InlineQuery, Update};

use crate::{BOT_ID, TestContext, handle_callback_query, member, message, reply, user};
use slovobot_pro::bot::inline::{
    handle_chosen_inline_result, handle_guest_or_unknown_update, handle_inline_query,
    parse_inline_mode,
};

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
    let Some(ctx) = TestContext::new(&[chat_id], &[uid, other]).await else {
        return;
    };
    mock_defaults(&ctx);
    seed_user(&ctx, uid).await;
    seed_user(&ctx, other).await;
    seed_chat(&ctx, chat_id, "supergroup", true, false).await;
    sqlx::query("DELETE FROM anek_cache WHERE content_hash LIKE 'inl_e2e_p3_%'")
        .execute(ctx.pool())
        .await
        .unwrap();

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

    let secret = {
        let mut h = <sha2::Sha256 as sha2::Digest>::new();
        sha2::Digest::update(&mut h, b"slovobot-inline-offset-v1:");
        sha2::Digest::update(&mut h, b"test-token");
        let digest = sha2::Digest::finalize(h);
        let mut arr = [0_u8; 32];
        arr.copy_from_slice(&digest);
        arr
    };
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

    sqlx::query("DELETE FROM anek_cache WHERE content_hash LIKE 'inl_e2e_p3_%'")
        .execute(ctx.pool())
        .await
        .unwrap();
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
