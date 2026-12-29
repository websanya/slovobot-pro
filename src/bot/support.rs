use std::time::Duration;

use teloxide::payloads::{AnswerPreCheckoutQuerySetters, SendInvoiceSetters};
use teloxide::prelude::*;
use teloxide::types::{
    InlineKeyboardButton, InlineKeyboardMarkup, LabeledPrice, MessageKind, PreCheckoutQuery,
};
use tokio::time::timeout;

use super::{AppBot, AppState, commands::command_parts};
use crate::{db::support as db, error::AppResult};

const AMOUNTS: [i32; 5] = [10, 25, 50, 100, 250];
const TERMS: &str = "Это разовая поддержка Словобота через Telegram Stars. Звезды поступают на баланс бота. Все функции доступны и без оплаты. Для возврата напишите оператору и укажите номер чека из /paysupport. В чеке сохраняются ID плательщика, сумма и данные операции. Команда /forget_me удаляет тексты из архива, но сохраняет чеки для возвратов.";

async fn send_tip_menu(bot: &AppBot, chat: ChatId) -> AppResult<()> {
    let buttons = AMOUNTS.map(|amount| {
        InlineKeyboardButton::callback(format!("{amount} ⭐"), format!("tip:{amount}"))
    });
    bot.send_message(chat, "Поддержать Словобота\n\nЗвезды поступят на баланс этого бота. Это разовый платеж без подписки и дополнительных функций. Прочитайте /terms. Нажимая на сумму, вы принимаете эти условия. Оплату нужно отдельно подтвердить в Telegram.\n\nПомощь с оплатой /paysupport")
        .reply_markup(InlineKeyboardMarkup::new(buttons.chunks(3).map(|row| row.to_vec()))).await?;
    Ok(())
}

async fn send_paysupport(bot: &AppBot, state: &AppState, chat: ChatId) -> AppResult<()> {
    let mut text = match &state.cfg.telegram.stars_support_username {
        Some(name) => {
            format!("По вопросам оплаты и возврата напишите @{name}. Укажите номер чека.")
        }
        None => "По вопросам возврата обратитесь к оператору бота с номером чека.".to_owned(),
    };
    text.push_str("\nСлужба поддержки Telegram не обрабатывает запросы по этим платежам.");
    for (id, amount, refunded) in
        db::recent_receipts(state.db.pool(), state.bot_user_id, chat.0).await?
    {
        text.push_str(&format!("\nЧек №{id} · {amount} ⭐"));
        if refunded {
            text.push_str(" · возврат");
        }
    }
    bot.send_message(chat, text).await?;
    Ok(())
}

async fn preview_refund(bot: &AppBot, state: &AppState, chat: ChatId, id: i64) -> AppResult<()> {
    let Some((user, amount, date)) =
        db::refund_preview(state.db.pool(), state.bot_user_id, id).await?
    else {
        bot.send_message(chat, "Нет такого чека или звезды уже возвращены.")
            .await?;
        return Ok(());
    };
    let confirm = InlineKeyboardButton::callback(
        format!("Вернуть {amount} ⭐ по чеку №{id}"),
        format!("tip:refund:{id}"),
    );
    bot.send_message(chat, format!("Чек №{id} · {amount} ⭐ · {} UTC\nTelegram ID плательщика {user}\nСверьте данные перед возвратом.", date.format("%d.%m.%Y %H:%M")))
        .reply_markup(InlineKeyboardMarkup::new([[confirm]])).await?;
    Ok(())
}

async fn refund(bot: &AppBot, state: &AppState, chat: ChatId, id: i64) -> AppResult<()> {
    let pool = state.db.pool();
    let Some((user, charge)) = db::reserve_refund(pool, state.bot_user_id, id).await? else {
        bot.send_message(chat, "Нет такого чека или возврат уже запрошен.")
            .await?;
        return Ok(());
    };
    let reply = match bot
        .refund_star_payment(UserId(user as u64), charge.clone().into())
        .await
    {
        Ok(_) => {
            db::mark_refunded(pool, state.bot_user_id, user, &charge).await?;
            format!("Звезды по чеку №{id} возвращены.")
        }
        Err(teloxide::RequestError::Api(teloxide::ApiError::Unknown(ref message)))
            if message.split_ascii_whitespace().last() == Some("CHARGE_ALREADY_REFUNDED") =>
        {
            db::mark_refunded(pool, state.bot_user_id, user, &charge).await?;
            format!("Звезды по чеку №{id} уже возвращены.")
        }
        _ => format!(
            "Telegram не подтвердил возврат по чеку №{id}. Сверьте операцию в Telegram перед повтором через 10 минут."
        ),
    };
    bot.send_message(chat, reply).await?;
    Ok(())
}

pub(super) fn payment_command(text: &str, username: &str) -> bool {
    matches!(
        command_parts(text, username),
        Some(("refund" | "donate" | "terms" | "paysupport", _) | ("start", "support"))
    )
}

pub async fn handle_message(bot: &AppBot, msg: &Message, state: &AppState) -> AppResult<bool> {
    let chat = msg.chat.id;
    if !msg.chat.is_private() || msg.forward_origin().is_some() || msg.sender_chat.is_some() {
        return Ok(false);
    }
    if let MessageKind::RefundedPayment(event) = &msg.kind {
        let payment = &event.refunded_payment;
        if payment.currency == "XTR" && payment.invoice_payload.starts_with("tip:v1:") {
            db::mark_refunded(
                state.db.pool(),
                state.bot_user_id,
                chat.0,
                &payment.telegram_payment_charge_id.0,
            )
            .await?;
        }
        return Ok(true);
    }
    if !msg
        .from
        .as_ref()
        .is_some_and(|u| !u.is_bot && u.id.0 == chat.0 as u64)
    {
        return Ok(false);
    }
    if let Some(payment) = msg.successful_payment() {
        // A confirmed transaction must be recorded even after tips are switched off.
        if payment.currency == "XTR"
            && !payment.is_recurring
            && !payment.is_first_recurring
            && !payment.telegram_payment_charge_id.0.is_empty()
            && let Ok(amount) = i32::try_from(payment.total_amount)
            && let Some(id) = db::mark_paid(
                state.db.pool(),
                state.bot_user_id,
                chat.0,
                amount,
                &payment.invoice_payload,
                &payment.telegram_payment_charge_id.0,
                db::PaymentEvent::Message(msg.date),
            )
            .await?
        {
            bot.send_message(chat, format!("Спасибо за поддержку Словобота! Чек №{id} · {amount} ⭐\nПо вопросам оплаты /paysupport")).await?;
        }
        return Ok(true);
    }
    let Some((cmd, arg)) = msg
        .text()
        .and_then(|s| command_parts(s, &state.bot_username))
    else {
        return Ok(false);
    };
    match (cmd, arg) {
        ("start", "support") | ("donate", _) => {
            if state.cfg.telegram.stars_tips_enabled {
                send_tip_menu(bot, chat).await?;
            } else {
                bot.send_message(chat, "Прием звезд отключен.").await?;
            }
        }
        ("terms", _) => {
            bot.send_message(chat, TERMS).await?;
        }
        ("paysupport", _) => send_paysupport(bot, state, chat).await?,
        ("refund", arg) => {
            if msg.via_bot.is_none() && state.cfg.telegram.owner_user_id == Some(chat.0) {
                if let Ok(id) = arg.parse::<i64>()
                    && id > 0
                {
                    preview_refund(bot, state, chat, id).await?;
                } else {
                    bot.send_message(chat, "Укажите номер чека после /refund.")
                        .await?;
                }
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}

pub async fn handle_callback(bot: &AppBot, state: &AppState, q: &CallbackQuery) -> AppResult<()> {
    bot.answer_callback_query(q.id.clone()).await?;
    let Some(msg) = q.regular_message() else {
        return Ok(());
    };
    let chat = msg.chat.id;
    if !msg.chat.is_private()
        || q.from.is_bot
        || q.from.id.0 != chat.0 as u64
        || !msg
            .from
            .as_ref()
            .is_some_and(|u| u.id.0 == state.bot_user_id as u64)
        || msg.forward_origin().is_some()
    {
        return Ok(());
    }
    let Some(action) = q.data.as_deref().and_then(|s| s.strip_prefix("tip:")) else {
        return Ok(());
    };
    if let Some(raw) = action.strip_prefix("refund:") {
        if state.cfg.telegram.owner_user_id == Some(chat.0)
            && let Ok(id) = raw.parse::<i64>() && id > 0
            && msg.reply_markup().is_some_and(|markup| markup.inline_keyboard.iter().flatten().any(|button|
                matches!(&button.kind, teloxide::types::InlineKeyboardButtonKind::CallbackData(data) if Some(data) == q.data.as_ref())))
        {
            refund(bot, state, chat, id).await?;
            let _ = bot.edit_message_reply_markup(chat, msg.id).await;
        }
        return Ok(());
    }
    if !state.cfg.telegram.stars_tips_enabled {
        bot.send_message(chat, "Прием звезд отключен.").await?;
        return Ok(());
    }
    if action == "menu" {
        return send_tip_menu(bot, chat).await;
    }
    let Some(amount) = AMOUNTS.into_iter().find(|n| n.to_string() == action) else {
        return Ok(());
    };
    let payload = db::create_invoice(state.db.pool(), state.bot_user_id, chat.0, amount).await?;
    bot.send_invoice(
        chat,
        "Поддержать Словобота",
        "Звезды поступят на баланс бота. Разовый платеж без подписки и дополнительных функций.",
        payload,
        "XTR",
        [LabeledPrice::new("Поддержка", amount as u32)],
    )
    .provider_token("")
    .start_parameter("support")
    .await?;
    Ok(())
}

pub async fn handle_pre_checkout(
    bot: AppBot,
    q: PreCheckoutQuery,
    state: AppState,
) -> ResponseResult<()> {
    let valid = state.cfg.telegram.stars_tips_enabled
        && q.currency == "XTR"
        && !q.from.is_bot
        && !q.id.0.is_empty()
        && AMOUNTS.contains(&(q.total_amount as i32))
        && matches!(
            timeout(
                Duration::from_secs(3),
                db::bind_checkout(
                    state.db.pool(),
                    state.bot_user_id,
                    q.from.id.0 as i64,
                    q.total_amount as i32,
                    &q.invoice_payload,
                    &q.id.0,
                )
            )
            .await,
            Ok(Ok(true))
        );
    let answer = bot.answer_pre_checkout_query(q.id, valid);
    if valid {
        answer.await?;
    } else {
        answer
            .error_message("Этот счет недоступен. Запросите новый через /donate.")
            .await?;
    }
    Ok(())
}

// A dispatcher restart or a database outage can lose a payment update. Only
// reconcile invoices this bot approved. The history also contains unrelated transfers.
pub async fn reconcile_page(bot: &AppBot, state: &AppState, offset: u32) -> AppResult<u32> {
    let pool = state.db.pool();
    let bot_id = state.bot_user_id;
    if !db::needs_reconciliation(pool, bot_id).await? {
        return Ok(0);
    }
    #[derive(serde::Deserialize)]
    struct History {
        transactions: Vec<serde_json::Value>,
    }
    let history = bot
        .inner()
        .raw()
        .call::<_, History>(
            "getStarTransactions",
            &serde_json::json!({"offset": offset, "limit": 100}),
            Duration::from_secs(10),
        )
        .await
        .map_err(|err| err.request_error)?;
    for item in &history.transactions {
        let Some(charge) = item["id"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        if let Some(user) = item["receiver"]["user"]["id"].as_i64() {
            if item["receiver"]["type"] == "user" {
                db::mark_refunded(pool, bot_id, user, charge).await?;
            }
            continue;
        }
        let source = &item["source"];
        if source["type"] != "user"
            || source["transaction_type"] != "invoice_payment"
            || !source["subscription_period"].is_null()
            || item["nanostar_amount"].as_u64().unwrap_or_default() != 0
        {
            continue;
        }
        if let (Some(user), Some(payload), Some(amount)) = (
            source["user"]["id"].as_i64(),
            source["invoice_payload"].as_str(),
            item["amount"].as_i64().and_then(|a| i32::try_from(a).ok()),
        ) && payload.starts_with("tip:v1:")
        {
            let Some(date) = item["date"]
                .as_i64()
                .and_then(|s| chrono::DateTime::from_timestamp(s, 0))
            else {
                continue;
            };
            db::mark_paid(
                pool,
                bot_id,
                user,
                amount,
                payload,
                charge,
                db::PaymentEvent::History(date),
            )
            .await?;
        }
    }
    Ok(if history.transactions.len() == 100 {
        offset.saturating_add(100)
    } else {
        0
    })
}

async fn deliver_tip_alert(bot: &AppBot, state: &AppState, owner: i64) -> AppResult<bool> {
    let pool = state.db.pool();
    let bot_id = state.bot_user_id;
    let Some((id, amount, lease, refunded)) = db::claim_tip_alert(pool, bot_id).await? else {
        return Ok(false);
    };
    let status = if refunded {
        " · уже возвращены"
    } else {
        ""
    };
    let text = format!("Словобот получил чаевые · {amount} ⭐{status}\nЧек №{id}");
    bot.send_message(ChatId(owner), text).await?;
    db::finish_tip_alert(pool, bot_id, id, lease).await
}

pub async fn notify_tips(bot: AppBot, state: AppState) {
    let Some(owner) = state.cfg.telegram.owner_user_id.filter(|id| *id > 0) else {
        return;
    };
    while !state.shutdown.is_cancelled() {
        let attempt = deliver_tip_alert(&bot, &state, owner);
        let delay = match timeout(Duration::from_secs(20), attempt).await {
            Ok(Ok(true)) => 1,
            Ok(Ok(false)) => 5,
            _ => {
                tracing::warn!("Owner tip alert failed, retrying after lease expiry");
                60
            }
        };
        tokio::select! {
            _ = state.shutdown.cancelled() => return,
            _ = tokio::time::sleep(Duration::from_secs(delay)) => {}
        }
    }
}

pub async fn reconcile_payments(bot: AppBot, state: AppState) {
    let mut offset = 0;
    loop {
        let delay = match reconcile_page(&bot, &state, offset).await {
            Ok(next) => {
                offset = next;
                if next == 0 { 300 } else { 5 }
            }
            Err(_) => {
                tracing::warn!("Stars reconciliation failed, retrying in one minute");
                60
            }
        };
        tokio::select! {
            _ = state.shutdown.cancelled() => return,
            _ = tokio::time::sleep(Duration::from_secs(delay)) => {}
        }
    }
}
