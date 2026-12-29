use std::time::Duration;

use teloxide::payloads::{AnswerPreCheckoutQuerySetters, SendInvoiceSetters};
use teloxide::prelude::*;
use teloxide::types::{
    InlineKeyboardButton, InlineKeyboardMarkup, LabeledPrice, MessageKind, PreCheckoutQuery,
};
use tokio::time::timeout;

use super::{AppBot, AppState, commands::command_parts};
use crate::{db::support as db, error::AppResult};

const AMOUNTS: [i32; 3] = [50, 100, 250];
const TERMS: &str = "Это разовая поддержка оператора Словобота через Telegram Stars. Все функции доступны и без оплаты. Для возврата напишите оператору и укажите номер чека из /paysupport.";

async fn send_tip_menu(bot: &AppBot, chat: ChatId) -> AppResult<()> {
    let buttons = AMOUNTS.map(|amount| {
        InlineKeyboardButton::callback(format!("{amount} ⭐"), format!("tip:{amount}"))
    });
    bot.send_message(chat, "Поддержать Словобота\n\nЗвезды получит оператор этого бота. Это разовый платеж без подписки и дополнительных функций. Выберите сумму и подтвердите оплату в Telegram.\n\n/terms · /paysupport")
        .reply_markup(InlineKeyboardMarkup::new([buttons])).await?;
    Ok(())
}

async fn send_paysupport(bot: &AppBot, state: &AppState, chat: ChatId) -> AppResult<()> {
    let mut text = match &state.cfg.telegram.stars_support_username {
        Some(name) => {
            format!("По вопросам оплаты и возврата напишите @{name}. Укажите номер чека.")
        }
        None => "По вопросам возврата обратитесь к оператору бота с номером чека.".to_owned(),
    };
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
        _ => format!(
            "Telegram не подтвердил возврат по чеку №{id}. Сверьте операцию в Telegram перед повтором через 10 минут."
        ),
    };
    bot.send_message(chat, reply).await?;
    Ok(())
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
        ("start", "support") | ("donate", "") => {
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
                    refund(bot, state, chat, id).await?;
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
    if !state.cfg.telegram.stars_tips_enabled {
        bot.send_message(chat, "Прием звезд отключен.").await?;
        return Ok(());
    }
    let Some(action) = q.data.as_deref().and_then(|s| s.strip_prefix("tip:")) else {
        return Ok(());
    };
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
        "Разовый платеж оператору бота. Без подписки и дополнительных функций.",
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
