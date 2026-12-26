use std::sync::LazyLock;
use std::time::Duration;

use tokio::sync::Semaphore;

use crate::observability::{StickerPackOp, StickerPackOutcome};

use futures_util::stream::{self, StreamExt};
use rand::RngExt;
use teloxide::prelude::*;
use teloxide::types::{InputFile, InputSticker, StickerFormat};
use tracing::{debug, warn};

use crate::bot::telegram::{GROUP_ANONYMOUS_BOT_ID, download_file_bytes};
use crate::bot::{AppBot, AppState};
use crate::db::quotes::{self, StickerPackRow};
use crate::features::text::escape_html;
use crate::render::assets::decode_rgba_bounded_async;

use super::pack_helpers::{
    MAX_PACK_TITLE_CHARS, build_default_pack_title, extract_emoji_list, is_owner_unavailable,
    is_stickerset_full, make_pack_name,
};
use super::packs::{MAX_REGULAR_STICKERS_PER_PACK, resolve_new_pack_owners};

/// Short-lived external stickerpack import request awaiting explicit admin confirmation.
#[derive(Clone)]
pub struct PendingPackImport {
    pub chat_id: i64,
    pub chat_title: String,
    pub source_pack_name: String,
    pub source_pack_title: String,
}

const MAX_CREATE_STICKER_SET_BATCH: usize = 50;

/// Bounds concurrent pack imports independently so slow `addStickerToSet` API loops
/// never starve the global quote-renderer admission semaphore.
static PACK_IMPORT_SLOTS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(1));

pub(super) struct PackImportReport {
    pack: StickerPackRow,
    source_pack_name: String,
    imported_count: usize,
    skipped_non_static: usize,
    truncated_overflow: usize,
    failed_count: usize,
}

pub(super) enum PackImportError {
    AnonymousNeedsButton {
        source_pack_name: String,
        source_pack_title: String,
    },
    NeedsPrivateStart,
    Friendly(String),
}

pub(super) async fn import_external_pack_locked(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    chat_title: &str,
    source_pack_name: &str,
    caller_uid: Option<u64>,
) -> Result<PackImportReport, PackImportError> {
    let _import_permit = PACK_IMPORT_SLOTS.try_acquire().map_err(|_| {
        PackImportError::Friendly(format!(
            "{} Для повтора отправьте <code>/qpack import {}</code>.",
            super::render::QUOTE_BUSY,
            escape_html(source_pack_name),
        ))
    })?;
    let result = async {
    let set = bot.get_sticker_set(source_pack_name).await.inspect_err(|err| state.metrics.record_telegram_error(err)).map_err(|_| {
        PackImportError::Friendly(format!(
            "Не удалось найти стикерпак <code>{}</code> в Telegram. Проверьте ссылку или короткое имя.",
            escape_html(source_pack_name),
        ))
    })?;

    let mut static_items: Vec<(usize, String, Vec<String>)> = Vec::new();
    let mut skipped_non_static = 0usize;
    for (idx, st) in set.stickers.iter().enumerate() {
        if st.is_animated() || st.is_video() {
            skipped_non_static += 1;
            continue;
        }
        let emojis = extract_emoji_list("", st.emoji.as_deref(), "💜");
        static_items.push((idx, st.file.id.0.clone(), emojis));
    }

    if static_items.is_empty() {
        return Err(PackImportError::Friendly(format!(
            "В паке <a href=\"https://t.me/addstickers/{}\">{}</a> нет статических стикеров для импорта (только анимированные стикеры или видеостикеры).",
            escape_html(&set.name),
            escape_html(&set.title),
        )));
    }

    let truncated_overflow = static_items
        .len()
        .saturating_sub(MAX_REGULAR_STICKERS_PER_PACK as usize);
    static_items.truncate(MAX_REGULAR_STICKERS_PER_PACK as usize);

    let is_anon_caller = caller_uid.is_none() || caller_uid == Some(GROUP_ANONYMOUS_BOT_ID);
    let owner_candidates = resolve_new_pack_owners(caller_uid);
    if owner_candidates.is_empty() {
        return Err(if is_anon_caller {
            PackImportError::AnonymousNeedsButton {
                source_pack_name: set.name,
                source_pack_title: set.title,
            }
        } else {
            PackImportError::NeedsPrivateStart
        });
    }

    struct PreparedImportSticker {
        idx: usize,
        webp: Vec<u8>,
        emojis: Vec<String>,
    }

    // Download & normalize all static stickers to strict 512px WebP concurrently while preserving order
    let downloaded: Vec<Option<PreparedImportSticker>> = stream::iter(static_items)
        .map(|(idx, fid, emojis)| async move {
            let raw = download_file_bytes(bot, &state.metrics, &fid).await?;
            let img = decode_rgba_bounded_async(raw).await?;
            let (webp, _, _) = tokio::task::spawn_blocking(move || {
                crate::render::encode::encode_webp_sticker(&img, true, false)
            })
            .await
            .ok()?
            .ok()?;
            Some(PreparedImportSticker { idx, webp, emojis })
        })
        .buffer_unordered(1)
        .collect()
        .await;

    let mut prepared: Vec<PreparedImportSticker> = Vec::with_capacity(downloaded.len());
    let mut failed_count = 0usize;
    for item in downloaded {
        match item {
            Some(st) => prepared.push(st),
            None => failed_count += 1,
        }
    }
    prepared.sort_by_key(|st| st.idx);

    if prepared.is_empty() {
        return Err(PackImportError::Friendly(
            "Не удалось скачать и подготовить стикеры из исходного пака. Попробуйте еще раз позже."
                .to_owned(),
        ));
    }

    let pack_index = quotes::next_pack_index(state.db.pool(), chat_id.0)
        .await
        .map_err(|_| {
            PackImportError::Friendly(
                "Не удалось создать стикерпак. Попробуйте еще раз позже.".to_owned(),
            )
        })?;
    let pack_name = make_pack_name(chat_id.0, i64::from(pack_index), &state.bot_username);
    let pack_title =
        sanitize_import_pack_title(&set.title, chat_title, pack_index, &state.bot_username);

    let first_len = prepared.len().min(MAX_CREATE_STICKER_SET_BATCH);
    let mut created_owner = None;
    let mut last_err = None;
    for uid in &owner_candidates {
        let initial_stickers: Vec<InputSticker> = prepared[..first_len]
            .iter()
            .enumerate()
            .map(|(i, st)| InputSticker {
                sticker: InputFile::memory(st.webp.clone()).file_name(format!("s{i}.webp")),
                format: StickerFormat::Static,
                emoji_list: st.emojis.clone(),
                mask_position: None,
                keywords: vec![],
            })
            .collect();
        match bot
            .create_new_sticker_set(
                UserId(*uid as u64),
                &pack_name,
                &pack_title,
                initial_stickers,
            )
            .await
        {
            Ok(_) => {
                created_owner = Some(*uid);
                break;
            }
            Err(err) => {
                state.metrics.record_telegram_error(&err);
                last_err = Some(err.to_string());
            }
        }
    }

    let Some(owner_uid) = created_owner else {
        let err_str = last_err.unwrap_or_else(|| "unknown import error".to_owned());
        if is_owner_unavailable(&err_str) {
            return Err(if is_anon_caller {
                PackImportError::AnonymousNeedsButton {
                    source_pack_name: set.name,
                    source_pack_title: set.title,
                }
            } else {
                PackImportError::NeedsPrivateStart
            });
        }
        warn!(
            target: super::LOG_TARGET,
            error = %err_str,
            chat_id = chat_id.0,
            source = %set.name,
            "import createNewStickerSet failed"
        );
        return Err(PackImportError::Friendly(
            "Не удалось создать импортированный стикерпак в Telegram. Попробуйте еще раз позже."
                .to_owned(),
        ));
    };

    let mut imported_count = first_len;
    let rest_slice = &prepared[first_len..];
    for (offset, st) in rest_slice.iter().enumerate() {
        if rest_slice.len() > 15 && offset > 0 {
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        let sticker = InputSticker {
            sticker: InputFile::memory(st.webp.clone())
                .file_name(format!("s{}.webp", first_len + offset)),
            format: StickerFormat::Static,
            emoji_list: st.emojis.clone(),
            mask_position: None,
            keywords: vec![],
        };
        match bot
            .add_sticker_to_set(UserId(owner_uid as u64), &pack_name, sticker)
            .await
        {
            Ok(_) => imported_count += 1,
            Err(err) => {
                state.metrics.record_telegram_error(&err);
                let err_str = err.to_string();
                if is_stickerset_full(&err_str) {
                    break;
                }
                debug!(
                    target: super::LOG_TARGET,
                    error = %err_str,
                    pack_name = %pack_name,
                    "import addStickerToSet skipped one item"
                );
                failed_count += 1;
            }
        }
    }

    let live_count = bot
        .get_sticker_set(&pack_name)
        .await
        .inspect_err(|err| state.metrics.record_telegram_error(err))
        .ok()
        .map(|s| s.stickers.len() as i32)
        .unwrap_or(imported_count as i32)
        .max(1);

    let pack = quotes::create_pack_record(
        state.db.pool(),
        chat_id.0,
        pack_index,
        owner_uid,
        &pack_name,
        &pack_title,
        live_count,
    )
    .await
    .map_err(|_| {
        PackImportError::Friendly(format!(
            "Стикерпак создан в Telegram, но не привязался к чату. Привяжите его командой <code>/qpack link {}</code>.",
            escape_html(&pack_name),
        ))
    })?;

    Ok(PackImportReport {
        pack,
        source_pack_name: set.name,
        imported_count,
        skipped_non_static,
        truncated_overflow,
        failed_count,
    })
    }.await;
    let outcome = match &result {
        Ok(_) => StickerPackOutcome::Ok,
        Err(PackImportError::AnonymousNeedsButton { .. } | PackImportError::NeedsPrivateStart) => {
            StickerPackOutcome::NeedsStart
        }
        Err(PackImportError::Friendly(_)) => StickerPackOutcome::Error,
    };
    state
        .metrics
        .record_sticker_pack_op(StickerPackOp::Import, outcome);
    result
}

pub(super) fn format_import_success_html(report: &PackImportReport) -> String {
    let mut notes = Vec::new();
    if report.skipped_non_static > 0 {
        notes.push(format!(
            "пропущено анимированных/видео: {}",
            report.skipped_non_static
        ));
    }
    if report.truncated_overflow > 0 {
        notes.push(format!("сверх лимита 120: {}", report.truncated_overflow));
    }
    if report.failed_count > 0 {
        notes.push(format!("не загрузилось: {}", report.failed_count));
    }
    let notes_line = if notes.is_empty() {
        String::new()
    } else {
        format!("\nПримечание: {}.", notes.join(", "))
    };
    format!(
        "Импорт из <code>{}</code> завершен! ✅\n\
         Новый активный стикерпак #{}: <a href=\"https://t.me/addstickers/{}\">{}</a> ({}/{MAX_REGULAR_STICKERS_PER_PACK}, перенесено {} шт.).{notes_line}\n\
         Все новые команды <code>/qs</code> будут сохраняться в него.",
        escape_html(&report.source_pack_name),
        report.pack.pack_index,
        escape_html(&report.pack.pack_name),
        escape_html(&report.pack.pack_title),
        report.pack.sticker_count,
        report.imported_count,
    )
}

pub(super) fn store_pending_import(state: &AppState, pending: PendingPackImport) -> String {
    let token = format!("{:016x}", rand::rng().random::<u64>());
    state.pending_pack_imports.insert(token.clone(), pending);
    token
}

pub(super) fn sanitize_import_pack_title(
    source_title: &str,
    chat_title: &str,
    pack_index: i32,
    bot_username: &str,
) -> String {
    let cleaned: String = source_title
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.is_empty() {
        return build_default_pack_title(chat_title, pack_index, bot_username);
    }
    cleaned.chars().take(MAX_PACK_TITLE_CHARS).collect()
}
