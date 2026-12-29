use super::*;

const GROUP: i64 = -820044;
const USER: i64 = 820044;
const OWNER: i64 = 820045;

fn set_tips(ctx: &mut TestContext, enabled: bool) {
    let cfg = Arc::make_mut(&mut ctx.state.cfg);
    cfg.telegram.stars_tips_enabled = enabled;
    cfg.telegram.stars_support_username = Some("tips_e2e".into());
    cfg.telegram.owner_user_id = Some(OWNER);
}

async fn checkout(
    ctx: &TestContext,
    id: &str,
    from: i64,
    currency: &str,
    amount: i64,
    payload: &str,
) -> bool {
    let query = serde_json::from_value(json!({
        "id": id, "from": user(from), "currency": currency, "total_amount": amount,
        "invoice_payload": payload,
    }))
    .unwrap();
    ctx.mock.take_requests();
    slovobot_pro::bot::support::handle_pre_checkout(ctx.bot.clone(), query, ctx.state.clone())
        .await
        .unwrap();
    only_request(&ctx.mock, "answerPreCheckoutQuery").fields["ok"]
        .as_bool()
        .unwrap()
}

fn payment(payload: &str, charge: &str, kind: &str) -> Value {
    let mut m = message(USER, 30, USER, "");
    m.as_object_mut().unwrap().remove("text");
    m[kind] = json!({
        "currency": "XTR", "total_amount": 50, "invoice_payload": payload,
        "telegram_payment_charge_id": charge, "provider_payment_charge_id": "",
    });
    m
}

async fn expect_tip_alert(ctx: &TestContext, payload: &str, amount: i32, status: &str) {
    use slovobot_pro::bot::support::notify_tips;
    use std::time::Duration;
    use tokio::time::timeout;

    ctx.mock.take_requests();
    let mut state = ctx.state.clone();
    state.shutdown = ctx.state.shutdown.child_token();
    let shutdown = state.shutdown.clone();
    let worker = tokio::spawn(notify_tips(ctx.bot.clone(), state));
    let id: i64 = timeout(Duration::from_secs(8), async {
        loop {
            let delivered = sqlx::query_scalar("SELECT id FROM support_star_tips WHERE payload=$1 AND owner_alert_after IS NULL AND paid_at IS NOT NULL")
                .bind(payload).fetch_optional(ctx.pool()).await.unwrap();
            if let Some(id) = delivered {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap();
    shutdown.cancel();
    worker.await.unwrap();
    let alert = only_request(&ctx.mock, "sendMessage").fields;
    assert_eq!(alert["chat_id"], OWNER);
    assert_eq!(
        alert["text"],
        format!("Словобот получил чаевые · {amount} ⭐{status}\nЧек №{id}")
    );
}

async fn invoice(ctx: &TestContext) -> String {
    ctx.mock.take_requests();
    ctx.callback("good", USER, "tip:50", message(USER, 5, BOT_ID, "panel"))
        .await;
    let fields = only_request(&ctx.mock, "sendInvoice").fields;
    assert_eq!(fields["chat_id"], USER);
    assert_eq!(fields["currency"], "XTR");
    assert_eq!(fields["prices"][0]["amount"], 50);
    assert_eq!(fields["start_parameter"], "support");
    fields["payload"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn support_is_private_and_refunds_only_the_selected_charge_once() {
    let Some(mut ctx) = TestContext::new(&[USER, GROUP, OWNER], &[USER, OWNER]).await else {
        return;
    };
    sqlx::query("DELETE FROM support_star_tips WHERE bot_id = $1 AND user_id = $2")
        .bind(BOT_ID)
        .bind(USER)
        .execute(ctx.pool())
        .await
        .unwrap();
    ctx.mock
        .set_response("sendInvoice", message(USER, 4, BOT_ID, "invoice"));
    ctx.mock.set_response("answerPreCheckoutQuery", json!(true));
    ctx.mock.set_response("refundStarPayment", json!(true));
    ctx.send(message(USER, 1, USER, "/start")).await;
    assert!(
        ctx.mock
            .requests("sendMessage")
            .iter()
            .all(|r| !r.fields.to_string().contains("tip:menu"))
    );
    ctx.callback("off", USER, "tip:50", message(USER, 2, BOT_ID, "panel"))
        .await;
    assert!(ctx.mock.requests("sendInvoice").is_empty());
    ctx.mock.take_requests();

    set_tips(&mut ctx, true);
    ctx.send(message(GROUP, 2, USER, "/donate")).await;
    ctx.callback("group", USER, "tip:50", message(GROUP, 3, BOT_ID, "panel"))
        .await;
    ctx.callback(
        "wrong-user",
        OWNER,
        "tip:50",
        message(USER, 3, BOT_ID, "panel"),
    )
    .await;
    ctx.callback(
        "wrong-price",
        USER,
        "tip:40",
        message(USER, 3, BOT_ID, "panel"),
    )
    .await;
    assert!(ctx.mock.requests("sendInvoice").is_empty());
    assert!(
        ctx.mock
            .requests("sendMessage")
            .iter()
            .all(|r| !r.fields.to_string().contains("tip:"))
    );
    ctx.mock.take_requests();
    ctx.send(message(USER, 4, USER, "/start")).await;
    assert!(
        ctx.mock
            .requests("sendMessage")
            .iter()
            .any(|r| r.fields.to_string().contains("tip:menu"))
    );
    ctx.mock.take_requests();
    ctx.send(message(USER, 5, USER, "/start support")).await;
    let menu = only_request(&ctx.mock, "sendMessage").fields;
    let rows = menu["reply_markup"]["inline_keyboard"].as_array().unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| row.as_array().unwrap().len())
            .collect::<Vec<_>>(),
        [3, 2]
    );
    let buttons: Vec<_> = rows
        .iter()
        .flat_map(|row| row.as_array().unwrap())
        .map(|button| button["callback_data"].as_str().unwrap())
        .collect();
    assert_eq!(
        buttons,
        ["tip:10", "tip:25", "tip:50", "tip:100", "tip:250"]
    );

    for amount in [10, 25] {
        ctx.mock.take_requests();
        ctx.callback(
            &format!("new-{amount}"),
            USER,
            &format!("tip:{amount}"),
            message(USER, 5, BOT_ID, "panel"),
        )
        .await;
        let fields = only_request(&ctx.mock, "sendInvoice").fields;
        assert_eq!(fields["prices"][0]["amount"], amount);
        let payload = fields["payload"].as_str().unwrap();
        assert!(
            checkout(
                &ctx,
                &format!("checkout-{amount}"),
                USER,
                "XTR",
                amount,
                payload
            )
            .await
        );
        let mut event = payment(payload, &format!("charge-{amount}"), "successful_payment");
        event["successful_payment"]["total_amount"] = json!(amount);
        ctx.send(event).await;
        let paid: bool = sqlx::query_scalar(
            "SELECT paid_at IS NOT NULL FROM support_star_tips WHERE payload=$1 AND amount=$2",
        )
        .bind(payload)
        .bind(amount as i32)
        .fetch_one(ctx.pool())
        .await
        .unwrap();
        assert!(paid);
        if amount == 10 {
            use slovobot_pro::bot::support::notify_tips;
            use slovobot_pro::db::support::{claim_tip_alert, finish_tip_alert};
            let mut state = ctx.state.clone();
            Arc::make_mut(&mut state.cfg).telegram.owner_user_id = Some(GROUP);
            tokio::time::timeout(
                std::time::Duration::from_secs(2),
                notify_tips(ctx.bot.clone(), state),
            )
            .await
            .unwrap();
            assert!(
                claim_tip_alert(ctx.pool(), BOT_ID + 1)
                    .await
                    .unwrap()
                    .is_none()
            );
            let (id, _, lease, _) = claim_tip_alert(ctx.pool(), BOT_ID).await.unwrap().unwrap();
            assert!(claim_tip_alert(ctx.pool(), BOT_ID).await.unwrap().is_none());
            sqlx::query("UPDATE support_star_tips SET owner_alert_after=now() WHERE id=$1")
                .bind(id)
                .execute(ctx.pool())
                .await
                .unwrap();
            assert!(
                !finish_tip_alert(ctx.pool(), BOT_ID, id, lease)
                    .await
                    .unwrap()
            );
        }
        expect_tip_alert(&ctx, payload, amount as i32, "").await;
    }
    ctx.mock.take_requests();

    let expired = invoice(&ctx).await;
    sqlx::query("UPDATE support_star_tips SET expires_at = now() WHERE payload = $1")
        .bind(&expired)
        .execute(ctx.pool())
        .await
        .unwrap();
    assert!(!checkout(&ctx, "expired", USER, "XTR", 50, &expired).await);
    let p = invoice(&ctx).await;
    set_tips(&mut ctx, false);
    assert!(!checkout(&ctx, "off", USER, "XTR", 50, &p).await);
    set_tips(&mut ctx, true);
    assert!(!checkout(&ctx, "bad", USER, "XTR", 100, &p).await);
    assert!(!checkout(&ctx, "unsupported", USER, "XTR", 40, &p).await);
    assert!(!checkout(&ctx, "bad", OWNER, "XTR", 50, &p).await);
    assert!(!checkout(&ctx, "bad", USER, "USD", 50, &p).await);
    assert!(!checkout(&ctx, "bad", USER, "XTR", 50, "unknown").await);
    ctx.send(payment(&p, "early", "successful_payment")).await;
    assert!(checkout(&ctx, "query", USER, "XTR", 50, &p).await);
    assert!(checkout(&ctx, "query", USER, "XTR", 50, &p).await);
    assert!(!checkout(&ctx, "query", OWNER, "XTR", 50, &p).await);
    assert!(!checkout(&ctx, "again", USER, "XTR", 50, &p).await);

    let second = invoice(&ctx).await;
    assert!(checkout(&ctx, "query2", USER, "XTR", 50, &second).await);
    ctx.send(payment(&second, "two", "successful_payment"))
        .await;
    ctx.mock.take_requests();
    set_tips(&mut ctx, false);
    ctx.send(payment(&p, "one", "successful_payment")).await;
    ctx.send(payment(&p, "one", "successful_payment")).await;
    let id: i64 = sqlx::query_scalar(
        "SELECT id FROM support_star_tips WHERE payload=$1 AND telegram_payment_charge_id='one'",
    )
    .bind(&p)
    .fetch_one(ctx.pool())
    .await
    .unwrap();
    assert!(
        only_request(&ctx.mock, "sendMessage").fields["text"]
            .as_str()
            .unwrap()
            .contains(&format!("№{id}"))
    );
    ctx.mock.take_requests();
    ctx.send(message(USER, 31, USER, "/paysupport")).await;
    let receipts = only_request(&ctx.mock, "sendMessage").fields;
    assert!(receipts["text"].as_str().unwrap().contains("@tips_e2e"));
    assert!(
        receipts["text"]
            .as_str()
            .unwrap()
            .contains(&format!("№{id}"))
    );
    let cmd = format!("/refund {id}");
    ctx.send(message(USER, 32, USER, &cmd)).await;
    ctx.send(message(GROUP, 33, OWNER, &cmd)).await;
    let mut forwarded = message(OWNER, 34, OWNER, &cmd);
    forwarded["forward_origin"] = json!({"type":"user","date":1767225600,"sender_user":user(USER)});
    ctx.send(forwarded).await;
    assert!(ctx.mock.requests("refundStarPayment").is_empty());
    ctx.mock.take_requests();
    ctx.edit(message(OWNER, 34, OWNER, &cmd)).await;
    let archived: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE chat_id=$1 AND message_id=34)",
    )
    .bind(OWNER)
    .fetch_one(ctx.pool())
    .await
    .unwrap();
    assert!(!archived);
    ctx.send(message(OWNER, 35, OWNER, &cmd)).await;
    let preview = only_request(&ctx.mock, "sendMessage").fields;
    assert!(
        preview["text"]
            .as_str()
            .unwrap()
            .contains(&USER.to_string())
    );
    assert!(preview["text"].as_str().unwrap().contains("50 ⭐"));
    let markup = preview["reply_markup"].clone();
    let data = markup["inline_keyboard"][0][0]["callback_data"]
        .as_str()
        .unwrap();
    ctx.callback(
        "forged",
        USER,
        data,
        message_with_markup(USER, 36, BOT_ID, "preview", markup.clone()),
    )
    .await;
    ctx.callback(
        "wrong-panel",
        OWNER,
        data,
        message(OWNER, 36, BOT_ID, "menu"),
    )
    .await;
    assert!(ctx.mock.requests("refundStarPayment").is_empty());
    ctx.mock.set_response(
        "editMessageReplyMarkup",
        message(OWNER, 36, BOT_ID, "preview"),
    );
    for click in ["confirm", "duplicate"] {
        ctx.callback(
            click,
            OWNER,
            data,
            message_with_markup(OWNER, 36, BOT_ID, "preview", markup.clone()),
        )
        .await;
    }
    let refund = only_request(&ctx.mock, "refundStarPayment").fields;
    assert_eq!(refund["user_id"], USER);
    assert_eq!(refund["telegram_payment_charge_id"], "one");
    let refunded = || {
        sqlx::query_scalar::<_, bool>(
            "SELECT refunded_at IS NOT NULL FROM support_star_tips WHERE payload=$1",
        )
        .bind(&second)
        .fetch_one(ctx.pool())
    };
    assert!(!refunded().await.unwrap());
    ctx.send(payment(&second, "two", "refunded_payment")).await;
    assert!(refunded().await.unwrap());
    expect_tip_alert(&ctx, &second, 50, " · уже возвращены").await;
    expect_tip_alert(&ctx, &p, 50, " · уже возвращены").await;
    set_tips(&mut ctx, true);
    let lost = invoice(&ctx).await;
    assert!(checkout(&ctx, "lost", USER, "XTR", 50, &lost).await);
    set_tips(&mut ctx, false);
    let source = json!({"type":"user","user":user(USER),"transaction_type":"invoice_payment","invoice_payload":lost});
    ctx.mock.set_response(
        "getStarTransactions",
        json!({"transactions":[
            {"id":"bad","amount":100,"date":1767225600,"source":source},
            {"id":"recovered","amount":50,"date":1767225600,"source":source},
        ]}),
    );
    for _ in 0..2 {
        assert_eq!(
            slovobot_pro::bot::support::reconcile_page(&ctx.bot, &ctx.state, 0)
                .await
                .unwrap(),
            0
        );
    }
    let recovered: (String, bool) = sqlx::query_as("SELECT telegram_payment_charge_id, refunded_at IS NOT NULL FROM support_star_tips WHERE payload=$1")
        .bind(&lost).fetch_one(ctx.pool()).await.unwrap();
    assert_eq!(recovered, ("recovered".into(), false));
    expect_tip_alert(&ctx, &lost, 50, "").await;
    ctx.mock.take_requests();
    ctx.send(payment(&lost, "wrong", "successful_payment"))
        .await;
    assert!(ctx.mock.requests("sendMessage").is_empty());
    for _ in 0..2 {
        ctx.send(payment(&lost, "recovered", "successful_payment"))
            .await;
    }
    assert!(
        slovobot_pro::db::support::claim_tip_alert(ctx.pool(), BOT_ID)
            .await
            .unwrap()
            .is_none()
    );
    let receipt = only_request(&ctx.mock, "sendMessage");
    assert!(receipt.fields["text"].as_str().unwrap().contains("Чек №"));
    ctx.mock.set_response(
        "getStarTransactions",
        json!({"transactions":[
            {"id":"recovered","amount":50,"date":1767225601,"receiver":source}
        ]}),
    );
    slovobot_pro::bot::support::reconcile_page(&ctx.bot, &ctx.state, 0)
        .await
        .unwrap();
    let restored: bool = sqlx::query_scalar(
        "SELECT refunded_at IS NOT NULL FROM support_star_tips WHERE payload=$1",
    )
    .bind(&lost)
    .fetch_one(ctx.pool())
    .await
    .unwrap();
    assert!(restored);
    ctx.drain().await;
}

#[tokio::test]
async fn migration_preserves_existing_receipts_and_expands_amounts() {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::raw_sql("CREATE SCHEMA slovo_tip_migration_test; SET LOCAL search_path TO slovo_tip_migration_test, pg_catalog")
        .execute(&mut *tx).await.unwrap();
    sqlx::raw_sql(include_str!("../../migrations/0037_star_tips.sql"))
        .execute(&mut *tx)
        .await
        .unwrap();
    for amount in [50, 100, 250] {
        sqlx::query("INSERT INTO support_star_tips (bot_id,user_id,amount,payload,checkout_query_id,checkout_approved_at,telegram_payment_charge_id,paid_at,expires_at) VALUES (1,1,$1,$2,$2,now(),$2,now(),now())")
            .bind(amount).bind(format!("old-{amount}")).execute(&mut *tx).await.unwrap();
    }
    sqlx::raw_sql(include_str!("../../migrations/0038_star_tip_amounts.sql"))
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("../../migrations/0039_tip_alerts.sql"))
        .execute(&mut *tx)
        .await
        .unwrap();
    let old: Vec<i32> = sqlx::query_scalar(
        "SELECT amount FROM support_star_tips WHERE paid_at IS NOT NULL AND owner_alert_after IS NULL ORDER BY amount",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert_eq!(old, [50, 100, 250]);
    for amount in [10, 25] {
        sqlx::query("INSERT INTO support_star_tips (bot_id,user_id,amount,payload,expires_at) VALUES (1,1,$1,$2,now())")
            .bind(amount).bind(format!("new-{amount}")).execute(&mut *tx).await.unwrap();
    }
    assert!(sqlx::query("INSERT INTO support_star_tips (bot_id,user_id,amount,payload,expires_at) VALUES (1,1,40,'invalid',now())").execute(&mut *tx).await.is_err());
    tx.rollback().await.unwrap();
}
