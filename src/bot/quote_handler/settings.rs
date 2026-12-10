use teloxide::payloads::{AnswerCallbackQuerySetters, EditMessageTextSetters, SendMessageSetters};
use teloxide::prelude::*;
use teloxide::types::{InlineKeyboardButton, InlineKeyboardMarkup, ParseMode};

use crate::bot::telegram::{is_chat_admin, is_message_from_chat_admin, send_html};
use crate::bot::{AppBot, AppState};
use crate::db::quotes::{self, QuoteSettings};
use crate::error::AppResult;
use crate::render::{PartialQuoteMode, QuoteBackdrop, QuoteBubbleStyle};

/// Interactive `/qsettings` inline keyboard menu.
pub async fn handle_qsettings_command(
    bot: &AppBot,
    state: &AppState,
    msg: &Message,
) -> AppResult<()> {
    let chat_id = msg.chat.id;
    let thread_id = msg.thread_id;

    if !is_message_from_chat_admin(bot, &state.metrics, msg).await {
        send_html(
            bot,
            &state.metrics,
            chat_id,
            thread_id,
            Some(msg.id),
            "Менять настройки цитат в группе могут только администраторы.",
        )
        .await?;
        return Ok(());
    }

    let settings =
        quotes::get_or_default_settings(state.db.pool(), chat_id.0, state.cfg.quotes.default_scale)
            .await?;
    let (text, kb) = render_qsettings_ui(&settings);

    let mut req = bot
        .send_message(chat_id, text)
        .parse_mode(ParseMode::Html)
        .reply_markup(kb);
    if let Some(tid) = thread_id {
        req = req.message_thread_id(tid);
    }
    if let Err(err) = req.await {
        if thread_id.is_some() && crate::bot::telegram::is_thread_not_found(&err) {
            state.metrics.record_telegram_error(&err);
            let (text2, kb2) = render_qsettings_ui(&settings);
            bot.send_message(chat_id, text2)
                .parse_mode(ParseMode::Html)
                .reply_markup(kb2)
                .await?;
        } else {
            return Err(err.into());
        }
    }
    Ok(())
}

pub async fn handle_qsettings_callback(
    bot: &AppBot,
    state: &AppState,
    q: &CallbackQuery,
) -> AppResult<()> {
    let Some(data) = q.data.as_deref() else {
        return Ok(());
    };
    let Some(rest) = data.strip_prefix("qset:") else {
        return Ok(());
    };
    let Some((scope_str, action)) = rest.split_once(':') else {
        return Ok(());
    };
    let Ok(scope_id) = scope_str.parse::<i64>() else {
        return Ok(());
    };

    let Some(msg) = q.regular_message() else {
        return Ok(());
    };
    if msg.chat.id.0 != scope_id {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Эта панель настроек относится к другому чату.")
            .show_alert(true)
            .await
            .inspect_err(|err| state.metrics.record_telegram_error(err));
        return Ok(());
    }

    if scope_id > 0 && (q.from.id.0 as i64) != scope_id {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Нельзя менять чужие личные настройки цитат.")
            .show_alert(true)
            .await
            .inspect_err(|err| state.metrics.record_telegram_error(err));
        return Ok(());
    }

    if scope_id < 0 && !is_chat_admin(bot, &state.metrics, ChatId(scope_id), q.from.id).await {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Менять настройки цитат могут только администраторы чата.")
            .show_alert(true)
            .await
            .inspect_err(|err| state.metrics.record_telegram_error(err));
        return Ok(());
    }

    let mut settings =
        quotes::get_or_default_settings(state.db.pool(), scope_id, state.cfg.quotes.default_scale)
            .await?;

    match action {
        "fmt" => {
            settings.output_format = match settings.output_format.as_str() {
                "webp" => "img".to_owned(),
                "img" | "image" => "png".to_owned(),
                _ => "webp".to_owned(),
            };
        }
        "style" => {
            settings.bubble_style = if settings.bubble_style.eq_ignore_ascii_case("classic") {
                "glass".to_owned()
            } else {
                "classic".to_owned()
            };
        }
        "bg" => {
            settings.backdrop_style = match settings.backdrop_style.as_str() {
                "aurora" => "mesh".to_owned(),
                "mesh" => "doodle".to_owned(),
                _ => "aurora".to_owned(),
            };
        }
        "partial" => {
            settings.partial_quote_mode = match settings.partial_quote_mode.as_str() {
                "framed" => "plain".to_owned(),
                "plain" => "off".to_owned(),
                _ => "framed".to_owned(),
            };
        }
        "topic" => settings.show_topic_badge = !settings.show_topic_badge,
        "reply" => settings.include_reply = !settings.include_reply,
        "media" => settings.include_media = !settings.include_media,
        "crop" => settings.smart_crop = !settings.smart_crop,
        "role" => settings.show_role_badge = !settings.show_role_badge,
        "scale" => {
            settings.scale = if settings.scale < 1.5 {
                2.0
            } else if settings.scale < 2.5 {
                3.0
            } else {
                1.0
            };
        }
        "emoji" => {
            const EMOJIS: &[&str] = &["💜", "💬", "🔥", "😂", "⭐", "🗿"];
            let idx = EMOJIS
                .iter()
                .position(|&e| e == settings.sticker_emoji)
                .map(|i| (i + 1) % EMOJIS.len())
                .unwrap_or(0);
            settings.sticker_emoji = EMOJIS[idx].to_owned();
        }
        "reset" => {
            settings = QuoteSettings::default_for(scope_id, state.cfg.quotes.default_scale);
        }
        _ => return Ok(()),
    }

    quotes::upsert_settings(state.db.pool(), &settings).await?;
    let (text, kb) = render_qsettings_ui(&settings);

    if let Some(msg) = q.regular_message() {
        let _ = bot
            .edit_message_text(msg.chat.id, msg.id, text)
            .parse_mode(ParseMode::Html)
            .reply_markup(kb)
            .await
            .inspect_err(|err| state.metrics.record_telegram_error(err));
    }
    let _ = bot
        .answer_callback_query(q.id.clone())
        .text("Сохранено")
        .await
        .inspect_err(|err| state.metrics.record_telegram_error(err));
    Ok(())
}

fn render_qsettings_ui(s: &QuoteSettings) -> (String, InlineKeyboardMarkup) {
    let on_off = |b: bool| if b { "Вкл." } else { "Выкл." };
    let fmt_label = match s.output_format.as_str() {
        "png" => "PNG без фона",
        "img" | "image" => "Фото на фоне",
        _ => "Стикер WebP",
    };
    let style_label = match QuoteBubbleStyle::from_db(&s.bubble_style) {
        QuoteBubbleStyle::Glass => "Стекло",
        QuoteBubbleStyle::Classic => "Классика",
    };
    let bg_label = match QuoteBackdrop::from_db(&s.backdrop_style) {
        QuoteBackdrop::Aurora => "Аврора",
        QuoteBackdrop::Mesh => "Меш",
        QuoteBackdrop::Doodle => "Дудл",
    };
    let partial_label = match PartialQuoteMode::from_db(&s.partial_quote_mode) {
        PartialQuoteMode::Framed => "В рамке",
        PartialQuoteMode::Plain => "Текст",
        PartialQuoteMode::Off => "Выкл.",
    };
    let text = format!(
        "⚙️ <b>Настройки цитат</b>\n\
         Изменения действуют на каждую новую цитату в этом чате.\n\
         Стиль: <i>{style_label}</i> · Фон (/q i, /q s): <i>{bg_label}</i> · Эмодзи: <i>Twemoji + Telegram Custom</i>"
    );

    let sc = s.scope_id;
    let kb = InlineKeyboardMarkup::new(vec![
        vec![
            InlineKeyboardButton::callback(
                format!("🖥 Формат: {fmt_label}"),
                format!("qset:{sc}:fmt"),
            ),
            InlineKeyboardButton::callback(
                format!("🔍 Масштаб: {:.0}x", s.scale),
                format!("qset:{sc}:scale"),
            ),
        ],
        vec![
            InlineKeyboardButton::callback(
                format!("✨ Стиль: {style_label}"),
                format!("qset:{sc}:style"),
            ),
            InlineKeyboardButton::callback(format!("🎨 Фон: {bg_label}"), format!("qset:{sc}:bg")),
        ],
        vec![
            InlineKeyboardButton::callback(
                format!("❝ Цитата: {partial_label}"),
                format!("qset:{sc}:partial"),
            ),
            InlineKeyboardButton::callback(
                format!("📌 Тема форума: {}", on_off(s.show_topic_badge)),
                format!("qset:{sc}:topic"),
            ),
        ],
        vec![
            InlineKeyboardButton::callback(
                format!("💬 Ответ (/q r): {}", on_off(s.include_reply)),
                format!("qset:{sc}:reply"),
            ),
            InlineKeyboardButton::callback(
                format!("📎 Медиа (/q m): {}", on_off(s.include_media)),
                format!("qset:{sc}:media"),
            ),
        ],
        vec![
            InlineKeyboardButton::callback(
                format!("🖼 Умная обрезка (/q c): {}", on_off(s.smart_crop)),
                format!("qset:{sc}:crop"),
            ),
            InlineKeyboardButton::callback(
                format!("🏷 Роль автора: {}", on_off(s.show_role_badge)),
                format!("qset:{sc}:role"),
            ),
        ],
        vec![
            InlineKeyboardButton::callback(
                format!("💟 Эмодзи пака: {}", s.sticker_emoji),
                format!("qset:{sc}:emoji"),
            ),
            InlineKeyboardButton::callback("↩️ Сбросить", format!("qset:{sc}:reset")),
        ],
    ]);
    (text, kb)
}
