#[allow(unused_imports)]
use crate::*;

#[tokio::test]
async fn changelog_returns_two_releases_without_appearing_in_help() {
    const GROUP: i64 = -1008880143;
    const USER: i64 = 880045;
    let Some(ctx) = TestContext::new(&[GROUP], &[USER]).await else {
        return;
    };
    ctx.send(message(GROUP, 1, USER, "/changelog")).await;
    let reply = only_request(&ctx.mock, "sendMessage");
    let text = reply.fields["text"].as_str().unwrap();
    assert_eq!(text.matches("<b>v").count(), 2);
    assert!(text.contains("https://github.com/websanya/slovobot-pro/blob/main/CHANGELOG.md"));
    ctx.mock.take_requests();
    ctx.send(message(GROUP, 2, USER, "/help")).await;
    let commands = only_request(&ctx.mock, "sendMessage");
    let normal = commands.fields["text"].as_str().unwrap();
    assert!(normal.contains("Возможности чата"));
    ctx.mock.take_requests();
    ctx.mock
        .set_response("getChatMember", member(USER, "administrator"));
    ctx.send(message(GROUP, 3, USER, "/settings")).await;
    let service = only_request(&ctx.mock, "sendMessage");
    let service_text = service.fields["text"].as_str().unwrap();
    assert!(service_text.contains("Настройки чата"));
    assert!(
        service.fields["reply_markup"]
            .to_string()
            .contains(&format!("start=cfg_{GROUP}"))
    );
    for cmd in ["changelog_post", "qsettings", "qpack"] {
        assert!(!normal.contains(&format!("/{cmd} ")), "{cmd}");
    }
}

#[tokio::test]
async fn release_announcements_respect_opt_in_and_concurrent_startup() {
    use slovobot_pro::bot::releases::announce_releases;

    const GROUP: i64 = -1008880144;
    const OTHER_GROUP: i64 = -1008880145;
    const ADMIN: i64 = 880046;
    const USER: i64 = 880047;
    let Some(ctx) = TestContext::new(&[GROUP, OTHER_GROUP], &[ADMIN, USER]).await else {
        return;
    };
    ctx.mock
        .set_response("getChatMember", member(USER, "member"));
    ctx.send(message(OTHER_GROUP, 1, USER, "/changelog_post"))
        .await;
    let response = only_request(&ctx.mock, "sendMessage");
    assert!(
        response.fields["text"]
            .as_str()
            .unwrap()
            .contains("Только администраторы")
    );

    ctx.mock
        .set_response("getChatMember", member(ADMIN, "administrator"));
    ctx.mock.take_requests();
    ctx.send(message(GROUP, 1, USER, "/changelog_status")).await;
    assert!(
        only_request(&ctx.mock, "sendMessage").fields["text"]
            .as_str()
            .unwrap()
            .contains("выключена")
    );
    ctx.mock.take_requests();
    ctx.send(message(GROUP, 2, ADMIN, "/changelog_post")).await;
    ctx.mock.take_requests();
    ctx.send(message(GROUP, 2, ADMIN, "/changelog_post")).await;
    assert!(
        ctx.mock.requests("sendMessage").is_empty(),
        "replayed command must not toggle again"
    );
    ctx.mock.take_requests();
    ctx.send(message(GROUP, 3, USER, "/changelog_status")).await;
    assert!(
        only_request(&ctx.mock, "sendMessage").fields["text"]
            .as_str()
            .unwrap()
            .contains("включена")
    );
    ctx.mock.take_requests();
    announce_releases(&ctx.bot, &ctx.state).await.unwrap();
    assert!(
        ctx.mock.take_requests().is_empty(),
        "opt-in starts at the installed release"
    );

    // Simulate the checkpoint retained from the previous public deployment.
    let public_versions: Vec<&str> = include_str!("../../CHANGELOG.md")
        .split("\n## [")
        .skip(1)
        .filter_map(|section| {
            let (heading, notes) = section.split_once('\n')?;
            let (version, _) = heading.split_once(']')?;
            if !version.starts_with(|c: char| c.is_ascii_digit()) {
                return None;
            }
            let is_shadow = notes
                .lines()
                .take_while(|line| !line.trim().starts_with("### "))
                .any(|line| line.trim() == "<!-- shadow -->");
            (!is_shadow).then_some(version)
        })
        .collect();
    let latest_public = public_versions[0];
    let previous: Vec<i32> = public_versions[1]
        .split('.')
        .map(|part| part.parse().unwrap())
        .collect();
    sqlx::query("UPDATE chats SET release_notification_version = $1, bot_status = 'administrator' WHERE chat_id = $2")
        .bind(&previous).bind(GROUP).execute(ctx.pool()).await.unwrap();
    sqlx::query("UPDATE chats SET release_notification_version = $1 WHERE chat_id = $2")
        .bind(&previous)
        .bind(OTHER_GROUP)
        .execute(ctx.pool())
        .await
        .unwrap();

    let (a, b) = tokio::join!(
        announce_releases(&ctx.bot, &ctx.state),
        announce_releases(&ctx.bot, &ctx.state)
    );
    a.unwrap();
    b.unwrap();
    let post = only_request(&ctx.mock, "sendMessage");
    assert_eq!(post.fields["chat_id"].as_i64(), Some(GROUP));
    assert!(
        post.fields["text"]
            .as_str()
            .unwrap()
            .contains(&format!("<b>Словобот v{latest_public}</b>"))
    );
    assert!(
        post.fields["text"]
            .as_str()
            .unwrap()
            .contains("/releases/tag/v")
    );

    ctx.mock.take_requests();
    // Re-running announce_releases must send nothing (including when current is a shadow release).
    announce_releases(&ctx.bot, &ctx.state).await.unwrap();
    assert!(
        ctx.mock.take_requests().is_empty(),
        "already-announced or shadow releases must not send another post"
    );

    ctx.send(message(GROUP, 4, ADMIN, "/changelog_post")).await;
    let response = only_request(&ctx.mock, "sendMessage");
    assert!(
        response.fields["text"]
            .as_str()
            .unwrap()
            .contains("выключена")
    );
    ctx.mock.take_requests();
    announce_releases(&ctx.bot, &ctx.state).await.unwrap();
    assert!(ctx.mock.take_requests().is_empty());
    let enabled: bool =
        sqlx::query_scalar("SELECT release_notifications FROM chats WHERE chat_id = $1")
            .bind(GROUP)
            .fetch_one(ctx.pool())
            .await
            .unwrap();
    assert!(!enabled);

    // MigrateToChatId during release announcement must migrate the chat, preserve the
    // subscription, roll back the undelivered version, and deliver to the new supergroup.
    const OLD_BASIC_GROUP: i64 = -8880244;
    const NEW_SUPERGROUP: i64 = -1008880244;
    let Some(mig_ctx) = TestContext::new(&[OLD_BASIC_GROUP, NEW_SUPERGROUP], &[ADMIN]).await else {
        return;
    };
    sqlx::query(
        "INSERT INTO chats (chat_id, chat_type, bot_status, release_notifications, release_notification_version)
         VALUES ($1, 'group', 'administrator', TRUE, $2)
         ON CONFLICT (chat_id) DO UPDATE SET
             bot_status = 'administrator',
             release_notifications = TRUE,
             release_notification_version = EXCLUDED.release_notification_version",
    )
    .bind(OLD_BASIC_GROUP)
    .bind(&previous)
    .execute(mig_ctx.pool())
    .await
    .unwrap();
    mig_ctx.mock.enqueue(
        "sendMessage",
        400,
        json!({
            "ok": false,
            "error_code": 400,
            "description": "Bad Request: group chat was upgraded to a supergroup chat",
            "parameters": {"migrate_to_chat_id": NEW_SUPERGROUP}
        }),
    );
    let needs_retry = announce_releases(&mig_ctx.bot, &mig_ctx.state)
        .await
        .unwrap();
    assert!(needs_retry);
    let old_exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM chats WHERE chat_id = $1)")
            .bind(OLD_BASIC_GROUP)
            .fetch_one(mig_ctx.pool())
            .await
            .unwrap();
    assert!(!old_exists);
    mig_ctx.mock.take_requests();
    let second_retry = announce_releases(&mig_ctx.bot, &mig_ctx.state)
        .await
        .unwrap();
    assert!(!second_retry);
    let migrated_post = only_request(&mig_ctx.mock, "sendMessage");
    assert_eq!(
        migrated_post.fields["chat_id"].as_i64(),
        Some(NEW_SUPERGROUP)
    );
    let still_subscribed: bool =
        sqlx::query_scalar("SELECT release_notifications FROM chats WHERE chat_id = $1")
            .bind(NEW_SUPERGROUP)
            .fetch_one(mig_ctx.pool())
            .await
            .unwrap();
    assert!(still_subscribed);
}

#[tokio::test]
async fn quoting_documents_renders_a_card_without_fetching_the_file() {
    const GROUP: i64 = -1008880154;
    const USER: i64 = 880054;
    let Some(ctx) = TestContext::new(&[GROUP, USER], &[USER]).await else {
        return;
    };
    let mut document = message(GROUP, 1, USER, "");
    document.as_object_mut().unwrap().remove("text");
    document["document"] = json!({
        "file_id": "quote_document",
        "file_unique_id": "unique_quote_document",
        "file_name": "example.pdf",
        "mime_type": "application/pdf",
        "file_size": 1024
    });
    ctx.send(document.clone()).await;
    sqlx::query("UPDATE messages SET special_payload = NULL WHERE chat_id = $1 AND message_id = 1")
        .bind(GROUP)
        .execute(ctx.pool())
        .await
        .unwrap();
    ctx.mock.take_requests();
    ctx.send(reply(message(GROUP, 2, USER, "/q"), document.clone()))
        .await;
    ctx.drain().await;
    let original_card = sent_quote_sticker(&ctx.mock, GROUP);
    assert!(
        !ctx.mock
            .requests("getFile")
            .iter()
            .any(|request| { request.fields.get("file_id") == Some(&json!("quote_document")) })
    );
    ctx.mock.take_requests();
    document["document"]["file_name"] = json!("renamed.pdf");
    ctx.send(reply(message(GROUP, 3, USER, "/q"), document))
        .await;
    ctx.drain().await;
    assert_ne!(original_card, sent_quote_sticker(&ctx.mock, GROUP));
    assert!(
        !ctx.mock
            .requests("getFile")
            .iter()
            .any(|request| { request.fields.get("file_id") == Some(&json!("quote_document")) })
    );
}

#[tokio::test]
async fn quote_shows_member_tag_of_regular_user() {
    const GROUP: i64 = -1008880197;
    const USER: i64 = 880197;
    const ADMIN: i64 = 880198;
    let Some(ctx) = TestContext::new(&[GROUP], &[USER, ADMIN]).await else {
        return;
    };
    let original = message(GROUP, 1, USER, "Original message");
    ctx.send(original.clone()).await;

    ctx.mock
        .set_response("getChatMember", member(USER, "member"));
    ctx.send(reply(message(GROUP, 2, USER, "/q"), original.clone()))
        .await;
    ctx.drain().await;
    let without_tag = sent_quote_sticker(&ctx.mock, GROUP);
    ctx.mock.take_requests();

    // The empty badge is cached now; a tag set by the bot must still reach the next quote.
    ctx.mock.set_response("setChatMemberTag", json!(true));
    let tag = "Хранитель мемов";
    slovobot_pro::bot::tag_votes::set_chat_member_tag(
        &ctx.bot,
        &ctx.state,
        GROUP,
        USER as u64,
        tag,
    )
    .await
    .unwrap();
    let mut tagged = member(USER, "member");
    tagged["tag"] = json!(tag);
    ctx.mock.set_response("getChatMember", tagged.clone());
    ctx.send(reply(message(GROUP, 3, USER, "/q"), original.clone()))
        .await;
    ctx.drain().await;
    let with_tag = sent_quote_sticker(&ctx.mock, GROUP);
    assert_ne!(with_tag, without_tag, "member tag must be drawn");
    let cached: (bool, Option<String>) = sqlx::query_as(
        "SELECT is_tg_admin, tg_admin_title FROM chat_members WHERE chat_id = $1 AND user_id = $2",
    )
    .bind(GROUP)
    .bind(USER)
    .fetch_one(ctx.pool())
    .await
    .unwrap();
    assert_eq!(cached, (false, Some(tag.to_owned())));
    ctx.mock.take_requests();

    ctx.send(reply(message(GROUP, 4, USER, "/q"), original.clone()))
        .await;
    ctx.drain().await;
    assert!(ctx.mock.requests("getChatMember").is_empty());
    assert_eq!(
        sent_quote_sticker(&ctx.mock, GROUP),
        with_tag,
        "cached tag must render the same quote"
    );
    ctx.mock.take_requests();

    // `/untag` checks the bot, the target, and then the calling admin twice.
    let manager = |id: i64| {
        let mut raw = member(id, "administrator");
        raw["can_manage_tags"] = json!(true);
        raw
    };
    for response in [manager(BOT_ID), tagged, manager(ADMIN), manager(ADMIN)] {
        ctx.mock.enqueue_ok("getChatMember", response);
    }
    ctx.mock
        .set_response("getChatMember", member(USER, "member"));
    ctx.send(reply(message(GROUP, 5, ADMIN, "/untag"), original.clone()))
        .await;
    assert_eq!(
        only_request(&ctx.mock, "setChatMemberTag").fields["tag"],
        ""
    );
    ctx.drain().await;
    ctx.mock.take_requests();
    ctx.send(reply(message(GROUP, 6, USER, "/q"), original.clone()))
        .await;
    ctx.drain().await;
    assert_eq!(
        sent_quote_sticker(&ctx.mock, GROUP),
        without_tag,
        "removed tag must disappear from the next quote"
    );
    ctx.mock.take_requests();

    // Verify raw tag_color from getChatMember is persisted and changes rendered pixels,
    // and that restricted members with is_member=false have their tag cleared.
    sqlx::query("UPDATE chat_members SET admin_checked_at = NULL WHERE chat_id = $1")
        .bind(GROUP)
        .execute(ctx.pool())
        .await
        .unwrap();
    let mut colored = member(USER, "member");
    colored["tag"] = json!(tag);
    colored["tag_color"] = json!("#FF6B6B");
    ctx.mock.set_response("getChatMember", colored);
    ctx.send(reply(message(GROUP, 7, USER, "/q"), original.clone()))
        .await;
    ctx.drain().await;
    let colored_sticker = sent_quote_sticker(&ctx.mock, GROUP);
    assert_ne!(
        colored_sticker, with_tag,
        "tag_color must change sticker pixels"
    );
    let cached_meta: (bool, Option<String>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT is_tg_admin, tg_admin_title, tg_member_role, tg_badge_color \
         FROM chat_members WHERE chat_id = $1 AND user_id = $2",
    )
    .bind(GROUP)
    .bind(USER)
    .fetch_one(ctx.pool())
    .await
    .unwrap();
    assert_eq!(
        cached_meta,
        (
            false,
            Some(tag.to_owned()),
            Some("member".to_owned()),
            Some("#FF6B6B".to_owned())
        )
    );
    ctx.mock.take_requests();

    // Cached color must render identically without calling Telegram again.
    ctx.send(reply(message(GROUP, 8, USER, "/q"), original.clone()))
        .await;
    ctx.drain().await;
    assert!(ctx.mock.requests("getChatMember").is_empty());
    assert_eq!(sent_quote_sticker(&ctx.mock, GROUP), colored_sticker);
    ctx.mock.take_requests();

    // A restricted user who left (is_member=false) must lose the tag in new quotes.
    sqlx::query("UPDATE chat_members SET admin_checked_at = NULL WHERE chat_id = $1")
        .bind(GROUP)
        .execute(ctx.pool())
        .await
        .unwrap();
    let left_restricted = json!({
        "status": "restricted",
        "user": user(USER),
        "is_member": false,
        "tag": tag,
        "can_send_messages": false,
        "can_send_audios": false,
        "can_send_documents": false,
        "can_send_photos": false,
        "can_send_videos": false,
        "can_send_video_notes": false,
        "can_send_voice_notes": false,
        "can_send_polls": false,
        "can_send_other_messages": false,
        "can_add_web_page_previews": false,
        "can_react_to_messages": false,
        "can_change_info": false,
        "can_invite_users": false,
        "can_pin_messages": false,
        "can_manage_topics": false,
        "until_date": 0,
    });
    ctx.mock.set_response("getChatMember", left_restricted);
    ctx.send(reply(message(GROUP, 9, USER, "/q"), original))
        .await;
    ctx.drain().await;
    assert_eq!(
        sent_quote_sticker(&ctx.mock, GROUP),
        without_tag,
        "left restricted user must not keep old tag in new quotes"
    );
}

#[tokio::test]
async fn quote_rendering_and_forward_batch() {
    const GROUP: i64 = -1008880131;
    const USER: i64 = 880031;
    let Some(mut ctx) = TestContext::new(&[GROUP, USER], &[USER]).await else {
        return;
    };

    let original = message(GROUP, 1, USER, "Original message");
    ctx.send(original.clone()).await;
    ctx.send(reply(message(GROUP, 2, USER, "/q"), original.clone()))
        .await;
    ctx.drain().await;
    let before_edit = sent_quote_sticker(&ctx.mock, GROUP);
    let metrics = ctx.state.metrics.render_prometheus(ctx.pool());
    assert!(metrics.contains("slovobot_command_duration_ms_count 1\n"));
    assert!(metrics.contains("slovobot_commands_by_name_total{command=\"q\"} 1\n"));
    assert!(metrics.contains("slovobot_quote_render_duration_ms_bucket{le=\"+Inf\"} 1\n"));
    assert!(metrics.contains("slovobot_quote_render_duration_ms_count 1\n"));
    assert!(metrics.lines().any(|line| {
        line.strip_prefix("slovobot_quote_render_duration_ms_sum ")
            .is_some_and(|sum| sum.parse::<u64>().is_ok())
    }));
    ctx.mock.take_requests();

    let mut edited = message(GROUP, 1, USER, "Edited message");
    edited["edit_date"] = json!(edited["date"].as_i64().unwrap() + 1);
    ctx.edit(edited).await;
    let archived: String =
        sqlx::query_scalar("SELECT text FROM messages WHERE chat_id = $1 AND message_id = 1")
            .bind(GROUP)
            .fetch_one(ctx.pool())
            .await
            .unwrap();
    assert_eq!(archived, "Edited message");

    ctx.send(reply(message(GROUP, 3, USER, "/q"), original.clone()))
        .await;
    ctx.drain().await;
    assert_ne!(
        sent_quote_sticker(&ctx.mock, GROUP),
        before_edit,
        "rendering the same reply must use the edited archive text"
    );
    ctx.mock.take_requests();

    ctx.send(reply(message(GROUP, 4, USER, "/q i"), original))
        .await;
    ctx.drain().await;
    let images = ctx.mock.requests("sendPhoto");
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].fields["chat_id"], GROUP);
    assert!(
        images[0].files.iter().any(|file| {
            let bytes = &file.bytes;
            bytes.len() >= 24 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" && &bytes[12..16] == b"IHDR"
        }),
        "backdrop quote must be a valid PNG photo"
    );
    ctx.mock.take_requests();

    let first = message(GROUP, 10, USER, "Before the album");
    let last = message(GROUP, 14, USER, "After the album");
    ctx.send(first.clone()).await;
    for id in 11..=13 {
        ctx.send(album_photo(GROUP, id, USER, "group-album")).await;
    }
    ctx.send(last.clone()).await;
    ctx.send(message(GROUP, 15, USER, "Outside the quote"))
        .await;
    ctx.send(reply(message(GROUP, 50, USER, "/q 3 t"), first.clone()))
        .await;
    ctx.drain().await;
    let forward = sent_quote_sticker(&ctx.mock, GROUP);
    ctx.mock.take_requests();

    ctx.send(reply(message(GROUP, 51, USER, "/q -3 t"), last))
        .await;
    ctx.drain().await;
    assert_eq!(sent_quote_sticker(&ctx.mock, GROUP), forward);
    ctx.mock.take_requests();

    sqlx::query("DELETE FROM messages WHERE chat_id = $1 AND message_id = 10")
        .bind(GROUP)
        .execute(ctx.pool())
        .await
        .unwrap();
    ctx.send(reply(message(GROUP, 52, USER, "/q 3 t"), first))
        .await;
    ctx.drain().await;
    assert_eq!(sent_quote_sticker(&ctx.mock, GROUP), forward);
    ctx.mock.take_requests();

    Arc::make_mut(&mut ctx.state.cfg).quotes.max_messages = 2;
    sqlx::query("INSERT INTO quote_settings (scope_id, include_media) VALUES ($1, FALSE)")
        .bind(USER)
        .execute(ctx.pool())
        .await
        .unwrap();
    let forward_origin = json!({
        "type": "user", "date": 1_700_000_000, "sender_user": user(USER)
    });
    for id in 20..=22 {
        let mut photo = album_photo(USER, id, USER, "dm-album");
        photo["forward_origin"] = forward_origin.clone();
        ctx.send(photo).await;
    }
    assert!(ctx.mock.requests("sendSticker").is_empty());
    assert_eq!(
        ctx.state
            .dm_forward_batches
            .get(&(USER, USER))
            .unwrap()
            .items
            .len(),
        3
    );
    let mut video_note = message(USER, 23, USER, "");
    video_note.as_object_mut().unwrap().remove("text");
    video_note["video_note"] = json!({
        "file_id": "video-note",
        "file_unique_id": "unique-video-note",
        "length": 100,
        "duration": 3,
        "thumbnail": {
            "file_id": "video-note-preview",
            "file_unique_id": "unique-video-note-preview",
            "width": 100,
            "height": 100
        }
    });
    video_note["forward_origin"] = forward_origin;
    ctx.send(video_note).await;

    let mut interleaved = album_photo(USER, 24, USER, "dm-album");
    interleaved["forward_origin"] = json!({
        "type": "user", "date": 1_700_000_000, "sender_user": user(USER)
    });
    ctx.send(interleaved).await;
    assert_eq!(
        ctx.state
            .dm_forward_batches
            .get(&(USER, USER))
            .unwrap()
            .items
            .len(),
        5
    );
    // The timer takes the batch out of the queue before rendering the sticker.
    // Check that deadline independently of rendering speed.
    tokio::time::timeout(Duration::from_secs(8), async {
        while ctx.state.dm_forward_batches.contains_key(&(USER, USER)) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("DM batch must flush at the six-second ceiling despite the longer debounce");
    ctx.drain().await;
    sent_quote_sticker(&ctx.mock, USER);
    assert!(ctx.mock.requests("getFile").is_empty());
    assert!(ctx.state.dm_forward_batches.is_empty());
}

pub(crate) fn sticker(file_id: &str, set_name: Option<&str>) -> Value {
    json!({
        "file_id": file_id, "file_unique_id": format!("{file_id}-unique"),
        "type": "regular", "width": 512, "height": 512, "is_animated": false, "is_video": false,
        "set_name": set_name, "emoji": "😀"
    })
}

fn sticker_set(name: &str, title: &str, stickers: &[Value]) -> Value {
    json!({"name": name, "title": title, "sticker_type": "regular", "stickers": stickers})
}

#[tokio::test]
async fn group_sticker_pack_lifecycle() {
    const GROUP: i64 = -1008880141;
    const ADMIN: i64 = 880041;
    const USER: i64 = 880052;
    const PACK: &str = "g1008880141_p1_by_e2etestbot";
    let Some(ctx) = TestContext::new(&[GROUP], &[ADMIN, USER]).await else {
        return;
    };
    ctx.mock
        .set_response("getChatMember", member(ADMIN, "administrator"));

    let stickers = (1..=120)
        .map(|index| sticker(&format!("pack-sticker-{index}"), Some(PACK)))
        .collect::<Vec<_>>();
    ctx.mock.enqueue_ok(
        "getStickerSet",
        sticker_set(PACK, "Test pack", &stickers[..1]),
    );
    let source = message(GROUP, 1, USER, "A quote for the pack");
    ctx.send(source.clone()).await;
    ctx.send(reply(message(GROUP, 2, ADMIN, "/qs"), source.clone()))
        .await;
    ctx.drain().await;
    let create = only_request(&ctx.mock, "createNewStickerSet");
    assert_eq!(create.fields["user_id"], ADMIN);
    assert_eq!(create.fields["name"], PACK);
    assert_eq!(create.files.len(), 1);
    assert_eq!(create.files[0].filename, "quote.webp");
    assert_eq!(
        create.fields["stickers"][0]["sticker"],
        format!("attach://{}", create.files[0].field)
    );
    assert!(is_webp(&create.files[0].bytes));
    assert!(
        only_request(&ctx.mock, "sendMessage").fields["text"]
            .as_str()
            .unwrap()
            .contains("(1/120)")
    );
    ctx.mock.take_requests();

    ctx.mock.enqueue_ok(
        "getStickerSet",
        sticker_set(PACK, "Test pack", &stickers[..2]),
    );
    ctx.send(reply(message(GROUP, 3, ADMIN, "/qs"), source.clone()))
        .await;
    ctx.drain().await;
    let add = only_request(&ctx.mock, "addStickerToSet");
    assert_eq!(add.fields["user_id"], ADMIN);
    assert_eq!(add.fields["name"], PACK);
    assert_eq!(add.files.len(), 1);
    assert_eq!(
        add.fields["sticker"]["sticker"],
        format!("attach://{}", add.files[0].field)
    );
    assert!(is_webp(&add.files[0].bytes));
    assert!(
        only_request(&ctx.mock, "sendMessage").fields["text"]
            .as_str()
            .unwrap()
            .contains("(2/120)")
    );
    ctx.mock.take_requests();
    ctx.state.auto_cleanup_secs.insert(GROUP, 45);
    ctx.mock
        .set_response("sendMessage", message(GROUP, 901, BOT_ID, "Pack reply"));

    sqlx::query(
        "UPDATE sticker_packs SET sticker_count = 118 WHERE chat_id = $1 AND pack_index = 1",
    )
    .bind(GROUP)
    .execute(ctx.pool())
    .await
    .unwrap();
    ctx.mock
        .enqueue_ok("getStickerSet", sticker_set(PACK, "Test pack", &stickers));
    ctx.send(reply(message(GROUP, 4, ADMIN, "/qs"), source))
        .await;
    ctx.drain_commands().await;
    assert_eq!(
        only_request(&ctx.mock, "getStickerSet").fields["name"],
        PACK
    );
    assert!(ctx.mock.requests("createNewStickerSet").is_empty());
    assert!(ctx.mock.requests("addStickerToSet").is_empty());
    let overflow = only_request(&ctx.mock, "sendMessage");
    assert!(
        overflow.fields["text"]
            .as_str()
            .unwrap()
            .contains("заполнен (120/120)")
    );
    let markup = &overflow.fields["reply_markup"];
    let callback_data = markup["inline_keyboard"][0][0]["callback_data"]
        .as_str()
        .unwrap();
    assert!(callback_data.starts_with("qpack:new:"));
    assert_eq!(cleanup_ttl(ctx.pool(), GROUP, 901).await, Some(120));
    let mut panel = message(GROUP, 901, BOT_ID, "Full pack");
    panel["reply_markup"] = markup.clone();
    ctx.mock.take_requests();

    ctx.callback("create-next-pack", ADMIN, callback_data, panel)
        .await;
    let edit = only_request(&ctx.mock, "editMessageText");
    assert!(
        edit.fields["text"]
            .as_str()
            .unwrap()
            .contains("Создан стикерпак #2")
    );
    assert_eq!(cleanup_ttl(ctx.pool(), GROUP, 901).await, None);
    ctx.state.auto_cleanup_secs.insert(GROUP, 0);
    ctx.mock.take_requests();

    ctx.send(message(GROUP, 5, ADMIN, "/qpack rename #1 Новое название"))
        .await;
    ctx.drain().await;
    let rename = only_request(&ctx.mock, "setStickerSetTitle");
    assert_eq!(rename.fields["name"], PACK);
    assert_eq!(rename.fields["title"], "Новое название");
    ctx.mock.take_requests();

    let mut sticker_message = message(GROUP, 6, USER, "");
    sticker_message.as_object_mut().unwrap().remove("text");
    sticker_message["sticker"] = stickers[0].clone();
    ctx.send(sticker_message.clone()).await;
    ctx.mock.enqueue_ok(
        "getStickerSet",
        sticker_set(PACK, "Новое название", &stickers[1..]),
    );
    ctx.send(reply(message(GROUP, 7, ADMIN, "/qd"), sticker_message))
        .await;
    ctx.drain().await;
    assert_eq!(
        only_request(&ctx.mock, "deleteStickerFromSet").fields["sticker"],
        "pack-sticker-1"
    );
    let (title, count): (String, i32) = sqlx::query_as(
        "SELECT pack_title, sticker_count FROM sticker_packs WHERE chat_id = $1 AND pack_index = 1",
    )
    .bind(GROUP)
    .fetch_one(ctx.pool())
    .await
    .unwrap();
    assert_eq!((title.as_str(), count), ("Новое название", 119));
    ctx.mock.take_requests();

    ctx.send(message(GROUP, 8, USER, "/qtop")).await;
    ctx.drain().await;
    let top = only_request(&ctx.mock, "sendMessage");
    assert!(top.fields["text"].as_str().unwrap().contains("1 раз"));
    assert!(top.fields["reply_markup"]["inline_keyboard"].is_array());
}

#[cfg(feature = "quotes")]
#[tokio::test]
async fn v1_14_1_group_self_text_quote_renders_with_delete_button_only() {
    const GROUP: i64 = -100_971_410_002;
    const USER: i64 = 71_413;

    let Some(ctx) = TestContext::new(&[GROUP], &[USER]).await else {
        return;
    };
    ctx.enable_all_modules(&[GROUP]).await;

    // У самоцитаты группы quote_ctx = None, поэтому в рендер передается command_msg_id
    // и стикер выходит с единственной кнопкой удаления, а кнопок Gold Pool (qt:) быть не должно.
    ctx.send(message(GROUP, 5, USER, "обычное сообщение перед цитатой"))
        .await;
    ctx.drain().await;
    ctx.mock.take_requests();

    // 1. `/q <текст>` в группе без реплая: рендер стикером, а не текстовой подсказкой.
    ctx.send(message(GROUP, 10, USER, "/q тест без реплая"))
        .await;
    ctx.drain().await;

    let stickers = ctx.mock.requests("sendSticker");
    assert_eq!(stickers.len(), 1, "self-text quote must render one sticker");
    assert!(
        ctx.mock.requests("sendMessage").is_empty(),
        "self-text quote must not answer with a text hint"
    );
    let markup = stickers[0].fields["reply_markup"].to_string();
    assert!(
        markup.contains("🗑 Удалить"),
        "delete button missing: {markup}"
    );
    assert!(markup.contains("del:"), "delete callback missing: {markup}");
    assert!(
        !markup.contains("qt:"),
        "gold pool buttons must not be rendered for a self-text quote: {markup}"
    );
    ctx.mock.take_requests();

    // 2. Голое `/q 3` без реплая: только подсказка использования текстом.
    ctx.send(message(GROUP, 11, USER, "/q 3")).await;
    ctx.drain().await;

    assert!(
        ctx.mock.requests("sendSticker").is_empty(),
        "bare /q flag without a reply must not render a sticker"
    );
    let hint = only_request(&ctx.mock, "sendMessage");
    assert_eq!(hint.fields["chat_id"], GROUP);
    assert!(
        hint.fields["text"]
            .as_str()
            .unwrap_or_default()
            .contains("/q"),
        "bare /q must answer with the usage hint: {hint:?}"
    );
    ctx.mock.take_requests();

    // 3. `/q i love rust` без реплая: слова внутри фразы не флаги, рендер идет стикером.
    ctx.send(message(GROUP, 12, USER, "/q i love rust")).await;
    ctx.drain().await;

    assert_eq!(
        ctx.mock.requests("sendSticker").len(),
        1,
        "self-text quote with plain words must render exactly one sticker"
    );
    assert!(
        ctx.mock.requests("sendPhoto").is_empty(),
        "words like i must not switch the output to a photo card"
    );
    assert!(
        ctx.mock.requests("sendMessage").is_empty(),
        "self-text quote must not answer with a text hint"
    );
    ctx.mock.take_requests();
}

#[cfg(feature = "quotes")]
#[tokio::test]
async fn q86_overflow_prompt_authorizes_and_supports_image_and_split_series() {
    const GROUP: i64 = -100_986_000_001;
    const AUTHOR: i64 = 86001;
    const ADMIN: i64 = 86002;
    const OTHER: i64 = 86003;

    let Some(ctx) = TestContext::new(&[GROUP], &[AUTHOR, ADMIN, OTHER]).await else {
        return;
    };
    ctx.enable_all_modules(&[GROUP]).await;

    let long_text = format!(
        "{}\n\n{}\n\n{}",
        "Первый абзац длинного сообщения для проверки переполнения. Здесь достаточно текста чтобы превысить лимит одного стикера. Бот должен предложить варианты действий с сообщением и не рендерить стикер сразу, а показать панель с кнопками выбора формата.",
        "Второй абзац тоже содержит много текста. Бот распознает что сообщение не помещается в один стикер и покажет панель с кнопками для выбора формата. Серия должна разбиваться на несколько читаемых частей без потери смысла и без обрезки слов.",
        "Третий абзац завершающий. Достаточно длинный чтобы точно вызвать переполнение и проверить все варианты ответа. Бот должен гарантированно разбить текст на серию стикеров и показать панель действий с серией в пак одним нажатием."
    );
    assert!(
        long_text.chars().count() >= 600,
        "test text must be at least 600 chars, got {}",
        long_text.chars().count()
    );

    let source = message(GROUP, 1, AUTHOR, &long_text);
    ctx.send(source.clone()).await;
    ctx.drain().await;
    ctx.mock.take_requests();

    ctx.send(reply(message(GROUP, 2, AUTHOR, "/q"), source.clone()))
        .await;
    ctx.drain().await;

    assert!(
        ctx.mock.requests("sendSticker").is_empty(),
        "overflow prompt must not send sticker yet"
    );

    let prompt = only_request(&ctx.mock, "sendMessage");
    let prompt_text = prompt.fields["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let markup = prompt.fields["reply_markup"].clone();

    let all_cb: Vec<String> = markup["inline_keyboard"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|row| row.as_array().unwrap())
        .filter_map(|btn| btn["callback_data"].as_str())
        .map(String::from)
        .collect();

    assert!(
        all_cb.iter().any(|c| c.starts_with("qt:ov:img:")),
        "missing qt:ov:img: in {all_cb:?}"
    );
    assert!(
        all_cb.iter().any(|c| c.starts_with("qt:ov:sp:")),
        "missing qt:ov:sp: in {all_cb:?}"
    );
    assert!(
        all_cb.iter().any(|c| c.starts_with("qt:ov:x:")),
        "missing qt:ov:x: in {all_cb:?}"
    );

    let img_cb = all_cb
        .iter()
        .find(|c| c.starts_with("qt:ov:img:"))
        .unwrap()
        .clone();
    ctx.mock.take_requests();

    // Non-owner, non-admin clicks qt:ov:img:* -> alert rejected, no sendPhoto
    ctx.mock
        .set_response("getChatMember", member(OTHER, "member"));
    let mut prompt_msg = message(GROUP, 200, BOT_ID, &prompt_text);
    prompt_msg["reply_markup"] = markup.clone();
    ctx.callback("ov-img-other", OTHER, img_cb.as_str(), prompt_msg)
        .await;
    ctx.drain().await;

    let answers = ctx.mock.requests("answerCallbackQuery");
    assert!(
        !answers.is_empty(),
        "expected answerCallbackQuery for non-admin rejection"
    );
    assert!(
        ctx.mock.requests("sendPhoto").is_empty(),
        "non-admin must not trigger sendPhoto"
    );
    ctx.mock.take_requests();

    // Author clicks qt:ov:img:* -> sendPhoto + delete prompt
    ctx.mock
        .set_response("getChatMember", member(AUTHOR, "member"));
    let mut prompt_msg2 = message(GROUP, 200, BOT_ID, &prompt_text);
    prompt_msg2["reply_markup"] = markup.clone();
    ctx.callback("ov-img-author", AUTHOR, img_cb.as_str(), prompt_msg2)
        .await;
    ctx.drain().await;

    assert!(
        !ctx.mock.requests("sendPhoto").is_empty(),
        "author must trigger sendPhoto"
    );
    assert!(
        !ctx.mock.requests("deleteMessage").is_empty(),
        "prompt must be deleted after image"
    );
    ctx.mock.take_requests();

    // Second /q on same message -> author clicks qt:ov:sp:* -> N sendSticker + 1 panel
    ctx.send(reply(message(GROUP, 3, AUTHOR, "/q"), source.clone()))
        .await;
    ctx.drain().await;

    let prompt2 = only_request(&ctx.mock, "sendMessage");
    let markup2 = prompt2.fields["reply_markup"].clone();
    let all_cb2: Vec<String> = markup2["inline_keyboard"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|row| row.as_array().unwrap())
        .filter_map(|btn| btn["callback_data"].as_str())
        .map(String::from)
        .collect();
    let sp_cb2 = all_cb2
        .iter()
        .find(|c| c.starts_with("qt:ov:sp:"))
        .unwrap()
        .clone();
    let prompt_text2 = prompt2.fields["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    ctx.mock.take_requests();

    let mut prompt_msg3 = message(GROUP, 201, BOT_ID, &prompt_text2);
    prompt_msg3["reply_markup"] = markup2.clone();
    ctx.callback("ov-sp-author", AUTHOR, sp_cb2.as_str(), prompt_msg3)
        .await;
    ctx.drain().await;

    let stickers = ctx.mock.requests("sendSticker");
    assert!(
        (2..=4).contains(&stickers.len()),
        "expected 2..=4 sendSticker calls, got {}",
        stickers.len()
    );

    let panels = ctx.mock.requests("sendMessage");
    assert_eq!(
        panels.len(),
        1,
        "expected exactly 1 shared sendMessage panel, got {}",
        panels.len()
    );
    let panel_text = panels[0].fields["text"].as_str().unwrap_or_default();
    assert!(
        panel_text.contains("Действия с серией"),
        "panel must contain «Действия с серией»: {panel_text}"
    );

    let panel_markup = panels[0].fields["reply_markup"].to_string();
    assert!(
        panel_markup.contains("Серию в пак"),
        "panel keyboard must contain «Серию в пак»: {panel_markup}"
    );
}

#[cfg(feature = "quotes")]
#[tokio::test]
async fn q86_series_pack_vote_checks_free_slots_and_never_splits_mid_pack() {
    const GROUP: i64 = -100_986_000_002;
    const USER: i64 = 86004;
    const ADMIN: i64 = 86005;
    const PACK: &str = "g100860000002_p1_by_e2etestbot";

    let Some(ctx) = TestContext::new(&[GROUP], &[USER, ADMIN]).await else {
        return;
    };
    ctx.enable_all_modules(&[GROUP]).await;

    let long_text = format!(
        "{}\n\n{}\n\n{}",
        "Первый абзац длинного сообщения. Достаточно текста чтобы превысить лимит одного стикера и вызвать переполнение. Бот должен разбить сообщение на серию стикеров и показать панель с голосованием за сохранение серии в пак. Текст должен быть заведомо длинным. Бот обязан корректно обработать переполнение. Проверяем все сценарии.",
        "Второй абзац тоже содержит много текста. Каждый абзац проверяется отдельно. Серия должна корректно разбиваться на части и не терять смысл при делении на стикеры. Каждая часть остается читабельной и понятной.",
        "Третий абзац завершающий. Вызываем переполнение и проверяем голосование за серию в пак. После успеха серия должна сохраниться в пак и панель должна обновиться. Проверяем что сохранение проходит без ошибок и дубликатов."
    );

    let source = message(GROUP, 1, USER, &long_text);
    ctx.send(source.clone()).await;
    ctx.drain().await;
    ctx.mock.take_requests();

    ctx.send(reply(message(GROUP, 2, USER, "/q"), source.clone()))
        .await;
    ctx.drain().await;

    let prompt = only_request(&ctx.mock, "sendMessage");
    let markup = prompt.fields["reply_markup"].clone();
    let all_cb: Vec<String> = markup["inline_keyboard"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|row| row.as_array().unwrap())
        .filter_map(|btn| btn["callback_data"].as_str())
        .map(String::from)
        .collect();
    let sp_cb = all_cb
        .iter()
        .find(|c| c.starts_with("qt:ov:sp:"))
        .unwrap()
        .clone();
    let prompt_text = prompt.fields["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    ctx.mock.take_requests();

    ctx.mock
        .set_response("getChatMember", member(USER, "member"));
    let mut prompt_msg = message(GROUP, 200, BOT_ID, &prompt_text);
    prompt_msg["reply_markup"] = markup.clone();
    ctx.callback("ov-sp", USER, sp_cb.as_str(), prompt_msg)
        .await;
    ctx.drain().await;

    let stickers = ctx.mock.requests("sendSticker");
    let n = stickers.len();
    assert!(n >= 2, "expected at least 2 stickers in series, got {n}");

    let panels = ctx.mock.requests("sendMessage");
    let panel = panels.last().unwrap();
    let panel_text = panel.fields["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let panel_markup = panel.fields["reply_markup"].clone();

    let vote_cb = panel_markup["inline_keyboard"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|row| row.as_array().unwrap())
        .filter_map(|btn| btn["callback_data"].as_str())
        .find(|cd| cd.contains(":v"))
        .unwrap()
        .to_string();
    let sticker_msg_id: i32 = vote_cb.split(':').nth(1).unwrap().parse().unwrap();
    ctx.mock.take_requests();

    sqlx::query(
        "INSERT INTO sticker_packs (chat_id, owner_user_id, pack_name, pack_title, sticker_count, pack_index) VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(GROUP)
    .bind(ADMIN)
    .bind(PACK)
    .bind("Test pack")
    .bind(119)
    .bind(1)
    .execute(ctx.pool())
    .await
    .unwrap();

    let pack_stickers_119 = (1..=119)
        .map(|i| sticker(&format!("ps-{i}"), Some(PACK)))
        .collect::<Vec<_>>();
    ctx.mock.enqueue_ok(
        "getStickerSet",
        sticker_set(PACK, "Test pack", &pack_stickers_119),
    );

    ctx.mock
        .set_response("getChatMember", member(ADMIN, "administrator"));
    let mut panel_msg = message(GROUP, 300, BOT_ID, &panel_text);
    panel_msg["reply_markup"] = panel_markup.clone();
    ctx.callback("vote-full", ADMIN, vote_cb.as_str(), panel_msg)
        .await;
    ctx.drain().await;

    assert!(
        ctx.mock.requests("addStickerToSet").is_empty(),
        "must not add stickers when pack is full (119 + {n} > 120)"
    );

    let offers = ctx.mock.requests("sendMessage");
    let has_new_offer = offers.iter().any(|msg| {
        msg.fields["reply_markup"]["inline_keyboard"]
            .as_array()
            .is_some_and(|rows| {
                rows.iter().any(|row| {
                    row.as_array().is_some_and(|buttons| {
                        buttons.iter().any(|btn| {
                            btn["callback_data"]
                                .as_str()
                                .is_some_and(|cd| cd.starts_with("qpack:new:"))
                        })
                    })
                })
            })
    });
    assert!(
        has_new_offer,
        "expected sendMessage offering qpack:new: when pack is full"
    );

    let saved: (bool,) = sqlx::query_as(
        "SELECT saved_to_pack FROM quote_sticker_contexts WHERE chat_id = $1 AND sticker_message_id = $2",
    )
    .bind(GROUP)
    .bind(sticker_msg_id)
    .fetch_one(ctx.pool())
    .await
    .unwrap();
    assert!(
        !saved.0,
        "saved_to_pack must remain FALSE after full-pack rejection"
    );
    ctx.mock.take_requests();

    sqlx::query(
        "UPDATE sticker_packs SET sticker_count = 110 WHERE chat_id = $1 AND pack_index = 1",
    )
    .bind(GROUP)
    .execute(ctx.pool())
    .await
    .unwrap();

    let pack_stickers_110 = (1..=110)
        .map(|i| sticker(&format!("ps-{i}"), Some(PACK)))
        .collect::<Vec<_>>();
    let pack_stickers_110n = (1..=(110 + n))
        .map(|i| sticker(&format!("ps-{i}"), Some(PACK)))
        .collect::<Vec<_>>();
    ctx.mock.enqueue_ok(
        "getStickerSet",
        sticker_set(PACK, "Test pack", &pack_stickers_110),
    );
    ctx.mock.enqueue_ok(
        "getStickerSet",
        sticker_set(PACK, "Test pack", &pack_stickers_110n),
    );

    ctx.mock
        .set_response("getChatMember", member(ADMIN, "administrator"));
    let mut panel_msg2 = message(GROUP, 300, BOT_ID, &panel_text);
    panel_msg2["reply_markup"] = panel_markup.clone();
    ctx.callback("vote-free", ADMIN, vote_cb.as_str(), panel_msg2)
        .await;
    ctx.drain().await;

    let adds = ctx.mock.requests("addStickerToSet");
    assert_eq!(
        adds.len(),
        n,
        "expected {n} addStickerToSet calls, got {}",
        adds.len()
    );

    let edits = ctx.mock.requests("editMessageReplyMarkup");
    assert!(
        !edits.is_empty(),
        "expected editMessageReplyMarkup after successful pack vote"
    );
    let edit_markup = edits[0].fields["reply_markup"].to_string();
    assert!(
        edit_markup.contains("Серия в паке"),
        "panel must be edited to «Серия в паке»: {edit_markup}"
    );

    let notices = ctx.mock.requests("sendMessage");
    let has_notice = notices.iter().any(|notice| {
        let text = notice.fields["text"].as_str().unwrap_or_default();
        text.contains("добавлена в стикерпак")
    });
    assert!(
        has_notice,
        "expected sendMessage notice containing «добавлена в стикерпак»"
    );

    let saved_after: (bool,) = sqlx::query_as(
        "SELECT saved_to_pack FROM quote_sticker_contexts WHERE chat_id = $1 AND sticker_message_id = $2",
    )
    .bind(GROUP)
    .bind(sticker_msg_id)
    .fetch_one(ctx.pool())
    .await
    .unwrap();
    assert!(
        saved_after.0,
        "saved_to_pack must be TRUE after successful pack vote"
    );
}

#[cfg(feature = "quotes")]
#[tokio::test]
async fn q86_qs_overflow_admin_confirmation_and_non_admin_rejection() {
    const GROUP: i64 = -100_986_000_003;
    const ADMIN: i64 = 86006;
    const OTHER: i64 = 86007;
    const PACK: &str = "g100986000003_p1_by_e2etestbot";

    let Some(ctx) = TestContext::new(&[GROUP], &[ADMIN, OTHER]).await else {
        return;
    };
    ctx.enable_all_modules(&[GROUP]).await;

    let long_text = format!(
        "{}\n\n{}\n\n{}",
        "Первый абзац длинного сообщения для проверки /qs переполнения. Здесь достаточно текста чтобы превысить лимит одного стикера. Бот должен предложить варианты подтверждения и не создавать пак сразу до решения администратора. Панель подтверждения должна содержать все возможные варианты.",
        "Второй абзац тоже содержит много текста. Проверяем кнопки подтверждения для /qs в группе. Каждая кнопка должна вести к своему действию и корректно обрабатывать права администратора. Обычный участник получает уведомление об отказе.",
        "Третий абзац завершающий. Вызываем переполнение и проверяем все кнопки панели подтверждения. Панель должна отображаться только администратору и быть недоступна обычным участникам. Все кнопки должны работать стабильно."
    );

    let source = message(GROUP, 1, OTHER, &long_text);
    ctx.send(source.clone()).await;
    ctx.drain().await;
    ctx.mock.take_requests();

    ctx.mock
        .set_response("getChatMember", member(ADMIN, "administrator"));
    ctx.send(reply(message(GROUP, 2, ADMIN, "/qs"), source.clone()))
        .await;
    ctx.drain().await;

    assert!(
        ctx.mock.requests("createNewStickerSet").is_empty(),
        "must not create pack yet"
    );
    assert!(
        ctx.mock.requests("addStickerToSet").is_empty(),
        "must not add stickers yet"
    );

    let panel = only_request(&ctx.mock, "sendMessage");
    let panel_text = panel.fields["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let markup = panel.fields["reply_markup"].clone();

    let all_cb: Vec<String> = markup["inline_keyboard"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|row| row.as_array().unwrap())
        .filter_map(|btn| btn["callback_data"].as_str())
        .map(String::from)
        .collect();

    assert!(
        all_cb.iter().any(|c| c.starts_with("qt:qso:sp:")),
        "missing qt:qso:sp: in {all_cb:?}"
    );
    assert!(
        all_cb.iter().any(|c| c.starts_with("qt:qso:one:")),
        "missing qt:qso:one: in {all_cb:?}"
    );
    assert!(
        all_cb.iter().any(|c| c.starts_with("qt:qso:img:")),
        "missing qt:qso:img: in {all_cb:?}"
    );
    assert!(
        all_cb.iter().any(|c| c.starts_with("qt:qso:x:")),
        "missing qt:qso:x: in {all_cb:?}"
    );

    let one_cb = all_cb
        .iter()
        .find(|c| c.starts_with("qt:qso:one:"))
        .unwrap()
        .clone();
    ctx.mock.take_requests();

    // Non-admin clicks qt:qso:one:* -> alert rejected, no createNewStickerSet
    ctx.mock
        .set_response("getChatMember", member(OTHER, "member"));
    let mut panel_msg = message(GROUP, 300, BOT_ID, &panel_text);
    panel_msg["reply_markup"] = markup.clone();
    ctx.callback("qso-one-other", OTHER, one_cb.as_str(), panel_msg)
        .await;
    ctx.drain().await;

    let answers = ctx.mock.requests("answerCallbackQuery");
    assert!(
        !answers.is_empty(),
        "expected answerCallbackQuery for non-admin rejection"
    );
    assert!(
        ctx.mock.requests("createNewStickerSet").is_empty(),
        "non-admin must not create pack"
    );
    ctx.mock.take_requests();

    // Admin clicks qt:qso:one:* -> creates pack with 1 WebP sticker
    ctx.mock
        .set_response("getChatMember", member(ADMIN, "administrator"));
    let mut panel_msg2 = message(GROUP, 300, BOT_ID, &panel_text);
    panel_msg2["reply_markup"] = markup.clone();
    ctx.callback("qso-one-admin", ADMIN, one_cb.as_str(), panel_msg2)
        .await;
    ctx.drain().await;

    let create = only_request(&ctx.mock, "createNewStickerSet");
    assert_eq!(create.fields["user_id"], ADMIN);
    assert_eq!(create.files.len(), 1);
    assert_eq!(create.files[0].filename, "quote.webp");
    assert!(is_webp(&create.files[0].bytes));
    ctx.mock.take_requests();

    // Second /qs on a new long message -> admin clicks qt:qso:sp:* -> adds N WebP stickers
    let long_text2 = format!(
        "{}\n\n{}\n\n{}",
        "Новый первый абзац для второго /qs. Достаточно текста чтобы вызвать переполнение стикера и показать панель подтверждения с кнопками сохранения серии. Бот должен предложить серию в пак и подтверждение администратора. Все ветки должны быть доступны для проверки.",
        "Второй абзац нового сообщения. Проверяем добавление серии в существующий пак. Каждый стикер серии должен быть отдельным файлом и корректно добавляться в пак. Серия не должна терять порядок частей. Каждое сообщение остается связным.",
        "Третий абзац. Все кнопки должны работать корректно. Добавление серии в пак завершается уведомлением и обновлением панели действий. Повторное нажатие не должно создавать дубликаты. Уведомление приходит тому же администратору."
    );
    let source2 = message(GROUP, 10, OTHER, &long_text2);
    ctx.send(source2.clone()).await;
    ctx.drain().await;
    ctx.mock.take_requests();

    ctx.mock
        .set_response("getChatMember", member(ADMIN, "administrator"));
    ctx.send(reply(message(GROUP, 11, ADMIN, "/qs"), source2.clone()))
        .await;
    ctx.drain().await;

    let panel2 = only_request(&ctx.mock, "sendMessage");
    let markup2 = panel2.fields["reply_markup"].clone();
    let all_cb2: Vec<String> = markup2["inline_keyboard"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|row| row.as_array().unwrap())
        .filter_map(|btn| btn["callback_data"].as_str())
        .map(String::from)
        .collect();
    let sp_cb2 = all_cb2
        .iter()
        .find(|c| c.starts_with("qt:qso:sp:"))
        .unwrap()
        .clone();
    let panel_text2 = panel2.fields["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    ctx.mock.take_requests();

    let pack_stickers_before = vec![sticker("qso-existing", Some(PACK))];
    ctx.mock.enqueue_ok(
        "getStickerSet",
        sticker_set(PACK, "Test pack", &pack_stickers_before),
    );
    let pack_stickers_after = (1..=4)
        .map(|index| sticker(&format!("qso-{index}"), Some(PACK)))
        .collect::<Vec<_>>();
    ctx.mock.enqueue_ok(
        "getStickerSet",
        sticker_set(PACK, "Test pack", &pack_stickers_after),
    );

    ctx.mock
        .set_response("getChatMember", member(ADMIN, "administrator"));
    let mut panel_msg3 = message(GROUP, 301, BOT_ID, &panel_text2);
    panel_msg3["reply_markup"] = markup2.clone();
    ctx.callback("qso-sp-admin", ADMIN, sp_cb2.as_str(), panel_msg3)
        .await;
    ctx.drain().await;

    let adds = ctx.mock.requests("addStickerToSet");
    assert!(
        !adds.is_empty(),
        "expected addStickerToSet calls after qt:qso:sp:"
    );
    for add in &adds {
        assert_eq!(add.files.len(), 1, "each addStickerToSet must have 1 file");
        assert!(is_webp(&add.files[0].bytes), "sticker must be WebP");
    }
}

#[cfg(feature = "quotes")]
#[tokio::test]
async fn q86_legacy_context_without_v2_fields_completes_pack_vote() {
    const GROUP: i64 = -100_986_000_004;
    const ADMIN: i64 = 86008;
    const USER: i64 = 86009;
    const STICKER_MSG_ID: i32 = 501;
    const PACK: &str = "g100986000004_p1_by_e2etestbot";

    let Some(ctx) = TestContext::new(&[GROUP], &[ADMIN, USER]).await else {
        return;
    };
    ctx.enable_all_modules(&[GROUP]).await;

    let source = message(GROUP, 1, USER, "Legacy quote source text for pack vote");
    ctx.send(source.clone()).await;
    ctx.drain().await;
    ctx.mock.take_requests();

    let legacy_payload = serde_json::json!({
        "message_ids": [1],
        "fallback_bubbles": [{
            "sender_id": USER,
            "sender_name": "Test User",
            "text": "Legacy quote text for pack vote without v2 fields"
        }],
        "include_reply": true,
        "include_media": true,
        "text_only": false,
        "smart_crop": true,
        "show_role_badge": false,
        "show_topic_badge": false,
        "style": "glass",
        "backdrop": "aurora",
        "sticker_emoji": "💜",
        "is_group": true
    });
    sqlx::query(
        "INSERT INTO quote_sticker_contexts (chat_id, sticker_message_id, source_message_id, thread_id, payload_json, expires_at, saved_to_pack) VALUES ($1, $2, $3, $4, $5, NOW() + INTERVAL '1 hour', $6)",
    )
    .bind(GROUP)
    .bind(STICKER_MSG_ID)
    .bind(1)
    .bind(None::<i64>)
    .bind(&legacy_payload)
    .bind(false)
    .execute(ctx.pool())
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO sticker_packs (chat_id, owner_user_id, pack_name, pack_title, sticker_count, pack_index) VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(GROUP)
    .bind(ADMIN)
    .bind(PACK)
    .bind("Test pack")
    .bind(5)
    .bind(1)
    .execute(ctx.pool())
    .await
    .unwrap();

    let pack_stickers = (1..=6)
        .map(|index| sticker(&format!("legacy-{index}"), Some(PACK)))
        .collect::<Vec<_>>();
    ctx.mock.enqueue_ok(
        "getStickerSet",
        sticker_set(PACK, "Test pack", &pack_stickers),
    );

    let vote_cb = format!("qt:{STICKER_MSG_ID}:v");
    ctx.mock
        .set_response("getChatMember", member(ADMIN, "administrator"));

    let mut panel_msg = message(GROUP, STICKER_MSG_ID + 1, BOT_ID, "👇 Действия с цитатой");
    let vote_markup = serde_json::json!({
        "inline_keyboard": [[
            { "text": "📌 В пак (0/5)", "callback_data": vote_cb.as_str() }
        ]]
    });
    panel_msg["reply_markup"] = vote_markup;

    ctx.callback("legacy-vote", ADMIN, vote_cb.as_str(), panel_msg)
        .await;
    ctx.drain().await;

    let add = only_request(&ctx.mock, "addStickerToSet");
    assert_eq!(add.fields["user_id"], ADMIN);
    assert_eq!(add.files.len(), 1);
    assert!(is_webp(&add.files[0].bytes));

    let saved: (bool,) = sqlx::query_as(
        "SELECT saved_to_pack FROM quote_sticker_contexts WHERE chat_id = $1 AND sticker_message_id = $2",
    )
    .bind(GROUP)
    .bind(STICKER_MSG_ID)
    .fetch_one(ctx.pool())
    .await
    .unwrap();
    assert!(
        saved.0,
        "saved_to_pack must be TRUE after legacy pack vote with an active pack"
    );
}

#[cfg(feature = "quotes")]
#[tokio::test]
async fn q86_no_avatar_flag_skips_avatar_and_persists_show_avatar_false() {
    const GROUP: i64 = -100_986_000_005;
    const USER: i64 = 86010;

    let Some(ctx) = TestContext::new(&[GROUP], &[USER]).await else {
        return;
    };
    ctx.enable_all_modules(&[GROUP]).await;

    let source = message(GROUP, 1, USER, "Короткое сообщение для проверки флага na");
    ctx.send(source.clone()).await;
    ctx.drain().await;
    ctx.mock.take_requests();

    ctx.send(reply(message(GROUP, 2, USER, "/q na"), source.clone()))
        .await;
    ctx.drain().await;

    let stickers = ctx.mock.requests("sendSticker");
    assert_eq!(
        stickers.len(),
        1,
        "expected exactly 1 sendSticker for /q na, got {}",
        stickers.len()
    );

    let payload: (serde_json::Value,) = sqlx::query_as(
        "SELECT payload_json FROM quote_sticker_contexts WHERE chat_id = $1 ORDER BY sticker_message_id DESC LIMIT 1",
    )
    .bind(GROUP)
    .fetch_one(ctx.pool())
    .await
    .unwrap();

    assert_eq!(
        payload.0["show_avatar"].as_bool(),
        Some(false),
        "show_avatar must be false in payload_json: {:?}",
        payload.0
    );
}

#[cfg(feature = "quotes")]
fn callback_data_prefix(markup: &Value, prefix: &str) -> String {
    let rows = markup["inline_keyboard"]
        .as_array()
        .unwrap_or_else(|| panic!("markup must contain inline_keyboard: {markup}"));
    rows.iter()
        .flat_map(|row| row.as_array().unwrap())
        .filter_map(|btn| btn["callback_data"].as_str())
        .find(|data| data.starts_with(prefix))
        .map(str::to_owned)
        .unwrap_or_else(|| panic!("missing {prefix} token in {markup}"))
}

#[cfg(feature = "quotes")]
async fn set_delete_trigger_commands(ctx: &TestContext, chat_id: i64, enabled: bool) {
    sqlx::query("UPDATE chats SET delete_trigger_commands = $1 WHERE chat_id = $2")
        .bind(enabled)
        .bind(chat_id)
        .execute(ctx.pool())
        .await
        .unwrap();
    ctx.state.delete_trigger_commands.invalidate(&chat_id);
}

#[cfg(feature = "quotes")]
#[tokio::test]
async fn q86_overflow_cancel_deletes_prompt_and_trigger_command_and_consumes_token() {
    const GROUP: i64 = -100_986_000_006;
    const AUTHOR: i64 = 86020;
    const ADMIN: i64 = 86021;

    let Some(ctx) = TestContext::new(&[GROUP], &[AUTHOR, ADMIN]).await else {
        return;
    };
    ctx.enable_all_modules(&[GROUP]).await;

    let long_text = format!(
        "{}\n\n{}\n\n{}",
        "Первый абзац длинного сообщения для проверки переполнения. Здесь достаточно текста чтобы превысить лимит одного стикера. Бот должен предложить варианты действий с сообщением и не рендерить стикер сразу, а показать панель с кнопками выбора формата.",
        "Второй абзац тоже содержит много текста. Бот распознает что сообщение не помещается в один стикер и покажет панель с кнопками для выбора формата. Серия должна разбиваться на несколько читаемых частей без потери смысла и без обрезки слов.",
        "Третий абзац завершающий. Достаточно длинный чтобы точно вызвать переполнение и проверить все варианты ответа. Бот должен гарантированно разбить текст на серию стикеров и показать панель действий с серией в пак одним нажатием."
    );
    assert!(
        long_text.chars().count() >= 600,
        "test text must be at least 600 chars, got {}",
        long_text.chars().count()
    );

    let source = message(GROUP, 1, AUTHOR, &long_text);
    ctx.send(source.clone()).await;
    ctx.drain().await;
    ctx.mock.take_requests();

    // Фаза 1: delete_trigger_commands включен, отмена удаляет и панель, и команду-триггер.
    set_delete_trigger_commands(&ctx, GROUP, true).await;
    ctx.mock
        .set_response("getChatMember", member(AUTHOR, "member"));
    ctx.send(reply(message(GROUP, 2, AUTHOR, "/q"), source.clone()))
        .await;
    ctx.drain().await;

    let prompt = only_request(&ctx.mock, "sendMessage");
    let prompt_text = prompt.fields["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let markup = prompt.fields["reply_markup"].clone();
    let cancel_cb = callback_data_prefix(&markup, "qt:ov:x:");
    ctx.mock.take_requests();

    let mut prompt_msg = message(GROUP, 200, BOT_ID, &prompt_text);
    prompt_msg["reply_markup"] = markup.clone();
    ctx.callback("ov-cancel-on", AUTHOR, cancel_cb.as_str(), prompt_msg)
        .await;
    ctx.drain().await;

    let answers: Vec<String> = ctx
        .mock
        .requests("answerCallbackQuery")
        .iter()
        .filter_map(|request| request.fields["text"].as_str().map(str::to_owned))
        .collect();
    assert!(
        answers.iter().any(|text| text == "Отменено"),
        "cancel must answer Отменено: {answers:?}"
    );
    let deleted: Vec<i64> = ctx
        .mock
        .requests("deleteMessage")
        .iter()
        .filter_map(|request| request.fields["message_id"].as_i64())
        .collect();
    assert!(
        deleted.contains(&200),
        "overflow prompt must be deleted on cancel: {deleted:?}"
    );
    assert!(
        deleted.contains(&2),
        "trigger command must be deleted when delete_trigger_commands is true: {deleted:?}"
    );

    // Токен потреблен: повторный клик по той же кнопке получает устаревание.
    ctx.mock.take_requests();
    let mut prompt_msg_again = message(GROUP, 200, BOT_ID, &prompt_text);
    prompt_msg_again["reply_markup"] = markup.clone();
    ctx.callback(
        "ov-cancel-replay",
        AUTHOR,
        cancel_cb.as_str(),
        prompt_msg_again,
    )
    .await;
    ctx.drain().await;

    let replayed: Vec<String> = ctx
        .mock
        .requests("answerCallbackQuery")
        .iter()
        .filter_map(|request| request.fields["text"].as_str().map(str::to_owned))
        .collect();
    assert!(
        replayed.iter().any(|text| text == "Кнопка устарела."),
        "consumed token must answer Кнопка устарела.: {replayed:?}"
    );
    assert!(
        ctx.mock.requests("deleteMessage").is_empty(),
        "consumed token must not delete anything again"
    );

    // Фаза 2: delete_trigger_commands выключен, команда-триггер остается на месте.
    set_delete_trigger_commands(&ctx, GROUP, false).await;
    let source2 = message(GROUP, 10, AUTHOR, &long_text);
    ctx.send(source2.clone()).await;
    ctx.drain().await;
    ctx.mock.take_requests();

    ctx.send(reply(message(GROUP, 11, AUTHOR, "/q"), source2.clone()))
        .await;
    ctx.drain().await;

    let prompt2 = only_request(&ctx.mock, "sendMessage");
    let prompt_text2 = prompt2.fields["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let markup2 = prompt2.fields["reply_markup"].clone();
    let cancel_cb2 = callback_data_prefix(&markup2, "qt:ov:x:");
    ctx.mock.take_requests();

    let mut prompt_msg2 = message(GROUP, 201, BOT_ID, &prompt_text2);
    prompt_msg2["reply_markup"] = markup2.clone();
    ctx.callback("ov-cancel-off", AUTHOR, cancel_cb2.as_str(), prompt_msg2)
        .await;
    ctx.drain().await;

    let deleted2: Vec<i64> = ctx
        .mock
        .requests("deleteMessage")
        .iter()
        .filter_map(|request| request.fields["message_id"].as_i64())
        .collect();
    assert!(
        deleted2.contains(&201),
        "overflow prompt must be deleted on cancel: {deleted2:?}"
    );
    assert!(
        !deleted2.contains(&11),
        "trigger command must stay when delete_trigger_commands is false: {deleted2:?}"
    );
}

#[cfg(feature = "quotes")]
#[tokio::test]
async fn q86_qs_overflow_pack_save_deletes_panel_when_notification_fails() {
    const GROUP: i64 = -100_986_000_007;
    const USER: i64 = 86022;
    const ADMIN: i64 = 86023;
    const PACK: &str = "g100860000007_p1_by_e2etestbot";

    let Some(ctx) = TestContext::new(&[GROUP], &[USER, ADMIN]).await else {
        return;
    };
    ctx.enable_all_modules(&[GROUP]).await;

    // Активный пак сеется как в q86_series_pack_vote: 110 стикеров, чтобы 110 + n влезло в 120.
    sqlx::query(
        "INSERT INTO sticker_packs (chat_id, owner_user_id, pack_name, pack_title, sticker_count, pack_index) VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(GROUP)
    .bind(ADMIN)
    .bind(PACK)
    .bind("Test pack")
    .bind(110)
    .bind(1)
    .execute(ctx.pool())
    .await
    .unwrap();

    let pack_stickers_110 = (1..=110)
        .map(|index| sticker(&format!("qso-{index}"), Some(PACK)))
        .collect::<Vec<_>>();
    let pack_stickers_full = (1..=120)
        .map(|index| sticker(&format!("qso-{index}"), Some(PACK)))
        .collect::<Vec<_>>();
    ctx.mock.enqueue_ok(
        "getStickerSet",
        sticker_set(PACK, "Test pack", &pack_stickers_110),
    );
    ctx.mock.enqueue_ok(
        "getStickerSet",
        sticker_set(PACK, "Test pack", &pack_stickers_full),
    );

    let long_text = format!(
        "{}\n\n{}\n\n{}",
        "Первый абзац длинного сообщения для проверки /qs переполнения. Здесь достаточно текста чтобы превысить лимит одного стикера. Бот должен предложить варианты подтверждения. ",
        "Второй абзац тоже содержит много текста. Проверяем кнопки подтверждения для /qs в группе. ",
        "Третий абзац завершающий. Вызываем переполнение и проверяем все кнопки панели подтверждения."
    );
    let source = message(GROUP, 1, USER, &long_text);
    ctx.send(source.clone()).await;
    ctx.drain().await;
    ctx.mock.take_requests();

    ctx.mock
        .set_response("getChatMember", member(ADMIN, "administrator"));
    ctx.send(reply(message(GROUP, 2, ADMIN, "/qs"), source.clone()))
        .await;
    ctx.drain().await;

    let panel = only_request(&ctx.mock, "sendMessage");
    let panel_text = panel.fields["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let markup = panel.fields["reply_markup"].clone();
    let save_cb = callback_data_prefix(&markup, "qt:qso:sp:");
    ctx.mock.take_requests();

    // Уведомление после добавления падает с 500, панель все равно должна удалиться.
    ctx.mock
        .enqueue_error("sendMessage", 500, "Internal Server Error");
    let mut panel_msg = message(GROUP, 300, BOT_ID, &panel_text);
    panel_msg["reply_markup"] = markup.clone();
    ctx.callback("qso-sp-broken", ADMIN, save_cb.as_str(), panel_msg)
        .await;
    ctx.drain().await;

    let adds = ctx.mock.requests("addStickerToSet");
    assert!(
        !adds.is_empty(),
        "qt:qso:sp: must add stickers to the active pack"
    );
    let deleted: Vec<i64> = ctx
        .mock
        .requests("deleteMessage")
        .iter()
        .filter_map(|request| request.fields["message_id"].as_i64())
        .collect();
    assert!(
        deleted.contains(&300),
        "overflow panel must be deleted even when the post-add notification fails: {deleted:?}"
    );
    ctx.mock.take_requests();

    // Второй клик по тому же токену: токен потреблен, дубликатов стикеров нет.
    let mut panel_msg_again = message(GROUP, 300, BOT_ID, &panel_text);
    panel_msg_again["reply_markup"] = markup.clone();
    ctx.callback("qso-sp-replay", ADMIN, save_cb.as_str(), panel_msg_again)
        .await;
    ctx.drain().await;

    let replayed: Vec<String> = ctx
        .mock
        .requests("answerCallbackQuery")
        .iter()
        .filter_map(|request| request.fields["text"].as_str().map(str::to_owned))
        .collect();
    assert!(
        replayed.iter().any(|text| text == "Кнопка устарела."),
        "consumed token must answer Кнопка устарела.: {replayed:?}"
    );
    assert_eq!(
        ctx.mock.requests("addStickerToSet").len(),
        0,
        "replayed token must not add duplicate stickers"
    );
}
