#[allow(unused_imports)]
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventNotice {
    /// Single slot per chat+topic so rapid reputation votes replace previous notices.
    Reputation,
    ReputationRejected,
    Toxic,
    ToxicRejected,
    NoFuck,
    GifVote,
    StickerVote,
    DailyReg,
    Cooldown,
    Hint,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SlotPolicy {
    pub key: &'static str,
    pub ttl_cap_secs: Option<u64>,
    pub fixed_ttl_secs: Option<u64>,
    pub min_visible_secs: i32,
}

impl EventNotice {
    pub(crate) const fn policy(self) -> SlotPolicy {
        match self {
            Self::Reputation => SlotPolicy {
                key: "reputation",
                ttl_cap_secs: None,
                fixed_ttl_secs: None,
                min_visible_secs: 3,
            },
            Self::ReputationRejected => SlotPolicy {
                key: "reputation_rejected",
                ttl_cap_secs: Some(20),
                fixed_ttl_secs: None,
                min_visible_secs: 0,
            },
            Self::Toxic => SlotPolicy {
                key: "toxic",
                ttl_cap_secs: None,
                fixed_ttl_secs: Some(120),
                min_visible_secs: 0,
            },
            Self::ToxicRejected => SlotPolicy {
                key: "toxic_rejected",
                ttl_cap_secs: Some(20),
                fixed_ttl_secs: None,
                min_visible_secs: 0,
            },
            Self::NoFuck => SlotPolicy {
                key: "nomat_event",
                ttl_cap_secs: None,
                fixed_ttl_secs: Some(120),
                min_visible_secs: 0,
            },
            Self::GifVote => SlotPolicy {
                key: "gif_vote",
                ttl_cap_secs: None,
                fixed_ttl_secs: None,
                min_visible_secs: 0,
            },
            Self::StickerVote => SlotPolicy {
                key: "sticker_vote",
                ttl_cap_secs: None,
                fixed_ttl_secs: None,
                min_visible_secs: 0,
            },
            Self::DailyReg => SlotPolicy {
                key: "reg",
                ttl_cap_secs: None,
                fixed_ttl_secs: None,
                min_visible_secs: 0,
            },
            Self::Cooldown => SlotPolicy {
                key: "cooldown",
                ttl_cap_secs: Some(30),
                fixed_ttl_secs: None,
                min_visible_secs: 0,
            },
            Self::Hint => SlotPolicy {
                key: "hint",
                ttl_cap_secs: Some(30),
                fixed_ttl_secs: None,
                min_visible_secs: 4,
            },
        }
    }
}

/// Longest excerpt of the rated post quoted in a reputation notice.
#[cfg(any(test, feature = "reputation"))]
const RATING_QUOTE_MAX_GRAPHEMES: usize = 200;
#[cfg(any(test, feature = "reputation"))]
const RATING_QUOTE_MAX_LINES: usize = 4;

/// Quote the start of the rated post as plain text, without carrying over Telegram
/// entities or turning a username in the post into another notification, then link
/// to the post when Telegram can open it by URL. Media without a caption gets only
/// the link.
#[cfg(any(test, feature = "reputation"))]
pub(crate) fn append_rating_context(
    html: &mut String,
    chat: &Chat,
    message_id: MessageId,
    text: Option<&str>,
) {
    if let Some(text) = text.map(str::trim).filter(|s| !s.is_empty()) {
        // Cut on grapheme boundaries before escaping so emoji and entities stay whole.
        let text = text.replace('@', "＠");
        let mut excerpt = String::new();
        let mut lines = 1;
        let mut cut = false;
        for (count, grapheme) in text.graphemes(true).enumerate() {
            let line_break = matches!(grapheme, "\n" | "\r\n");
            if count == RATING_QUOTE_MAX_GRAPHEMES
                || (line_break && lines == RATING_QUOTE_MAX_LINES)
            {
                cut = true;
                break;
            }
            lines += usize::from(line_break);
            excerpt.push_str(grapheme);
        }
        html.push_str("\n<blockquote>");
        html.push_str(&escape_html(excerpt.trim_end()));
        if cut {
            html.push('…');
        }
        html.push_str("</blockquote>");
    }
    if message_id.0 > 0
        && chat.is_supergroup()
        && let Some(url) = Message::url_of(chat.id, chat.username(), message_id)
    {
        html.push_str(&format!(
            "\n<a href=\"{}\">к сообщению</a>",
            escape_html(url.as_str())
        ));
    }
}

pub async fn send_ephemeral_html(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<MessageId>,
    html: &str,
) -> AppResult<()> {
    let chunks = split_telegram_html(html, MAX_TELEGRAM_HTML_UTF16);
    send_ephemeral_html_chunks_inner(bot, state, chat_id, thread_id, reply_to, &chunks, true).await
}

/// Sends an ephemeral HTML reply without ever scheduling `reply_to` for trigger-command deletion
/// (used when replying to the bot's own content, such as a `/q` quote sticker).
pub async fn send_ephemeral_html_keep_parent(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<MessageId>,
    html: &str,
) -> AppResult<()> {
    let chunks = split_telegram_html(html, MAX_TELEGRAM_HTML_UTF16);
    send_ephemeral_html_chunks_inner(bot, state, chat_id, thread_id, reply_to, &chunks, false).await
}

pub(crate) async fn send_ephemeral_html_chunks(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<MessageId>,
    chunks: &[String],
) -> AppResult<()> {
    send_ephemeral_html_chunks_inner(bot, state, chat_id, thread_id, reply_to, chunks, true).await
}

/// Sends an HTML reply to a group command and schedules it (plus the trigger command +20s after deletion)
/// for 7-minute auto-cleanup unless a user interacts with it.
pub async fn send_content_html(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<MessageId>,
    html: &str,
) -> AppResult<Message> {
    send_content_html_with_ttl(
        bot,
        state,
        chat_id,
        thread_id,
        reply_to,
        html,
        std::time::Duration::from_secs(CONTENT_AUTO_CLEANUP_SECS),
    )
    .await
}

/// Like [`send_content_html`], but uses a custom auto-cleanup TTL (e.g. 1 hour for evening daily summaries).
pub async fn send_content_html_with_ttl(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<MessageId>,
    html: &str,
    ttl: std::time::Duration,
) -> AppResult<Message> {
    let chunks = split_telegram_html(html, MAX_TELEGRAM_HTML_UTF16);
    send_content_html_chunks_inner(
        bot, state, chat_id, thread_id, reply_to, reply_to, &chunks, ttl, None,
    )
    .await
}

/// Sends `html` like `send_content_html` but attaches `custom_markup` to the last chunk.
pub async fn send_content_html_with_optional_markup(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<MessageId>,
    html: &str,
    custom_markup: Option<InlineKeyboardMarkup>,
) -> AppResult<Message> {
    let chunks = split_telegram_html(html, MAX_TELEGRAM_HTML_UTF16);
    send_content_html_chunks_inner(
        bot,
        state,
        chat_id,
        thread_id,
        reply_to,
        reply_to,
        &chunks,
        std::time::Duration::from_secs(CONTENT_AUTO_CLEANUP_SECS),
        custom_markup,
    )
    .await
}

/// Sends an HTML reply to a non-command group message (e.g. a taboo violation notice) and schedules
/// only the bot's reply for 7-minute auto-cleanup, never deleting `reply_to`.
pub async fn send_content_html_keep_parent(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<MessageId>,
    html: &str,
) -> AppResult<Message> {
    let chunks = split_telegram_html(html, MAX_TELEGRAM_HTML_UTF16);
    send_content_html_chunks_inner(
        bot,
        state,
        chat_id,
        thread_id,
        reply_to,
        None,
        &chunks,
        std::time::Duration::from_secs(CONTENT_AUTO_CLEANUP_SECS),
        None,
    )
    .await
}

/// Sends HTML chunks for a group message and schedules all chunks
/// (plus the trigger command +20s after deletion) for 7-minute auto-cleanup unless interacted with.
pub(crate) async fn send_content_html_chunks(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<MessageId>,
    chunks: &[String],
) -> AppResult<Message> {
    send_content_html_chunks_inner(
        bot,
        state,
        chat_id,
        thread_id,
        reply_to,
        reply_to,
        chunks,
        std::time::Duration::from_secs(CONTENT_AUTO_CLEANUP_SECS),
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn send_content_html_chunks_inner(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<MessageId>,
    trigger_message_id: Option<MessageId>,
    chunks: &[String],
    ttl: std::time::Duration,
    custom_markup: Option<InlineKeyboardMarkup>,
) -> AppResult<Message> {
    let mut group_root = trigger_message_id;
    let mut last_msg = None;
    let mut sent_ids = Vec::with_capacity(chunks.len());
    let owner_uid = lookup_command_owner(state, chat_id, trigger_message_id);
    let attach_delete = chat_id.0 < 0 && trigger_message_id.is_some();
    for (idx, chunk) in chunks.iter().enumerate() {
        let is_last = idx + 1 == chunks.len();
        let markup = if is_last {
            match &custom_markup {
                Some(cm) => Some(cm.clone()),
                None if attach_delete => Some(delete_button_markup(owner_uid.unwrap_or(0), None)),
                None => None,
            }
        } else {
            None
        };
        let sent = send_html_single_with_markup(
            bot,
            &state.metrics,
            chat_id,
            thread_id,
            if idx == 0 { reply_to } else { None },
            chunk,
            markup,
            true,
        )
        .await?;
        if sent.chat.is_group() || sent.chat.is_supergroup() {
            sent_ids.push(sent.id.0);
            record_bot_message_owner(state, chat_id, sent.id, owner_uid);
            record_bot_message_trigger(state, chat_id, sent.id, trigger_message_id);
            let root = group_root.get_or_insert(sent.id);
            if let Err(err) = schedule_content_message_cleanup_with_ttl(
                bot,
                state,
                chat_id,
                sent.id,
                trigger_message_id,
                Some(*root),
                ttl,
            )
            .await
            {
                warn!(
                    chat_id = chat_id.0,
                    error_kind = err.kind_str(),
                    "could not schedule content bot message cleanup"
                );
            }
        }
        last_msg = Some(sent);
    }
    if sent_ids.len() > 1 {
        record_bot_reply_group(state, chat_id, &sent_ids);
    }
    let last = last_msg.expect("HTML splitting always yields at least 1 chunk");
    crate::bot::mark_active_command_delivered(&state.metrics);
    Ok(last)
}

async fn send_ephemeral_html_chunks_inner(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<MessageId>,
    chunks: &[String],
    cleanup_reply_to_trigger: bool,
) -> AppResult<()> {
    let mut group_root = if cleanup_reply_to_trigger {
        reply_to
    } else {
        None
    };
    let trigger_id = if cleanup_reply_to_trigger {
        reply_to
    } else {
        None
    };
    let seconds = if chat_id.0 < 0 {
        state
            .chat_settings()
            .auto_cleanup_secs(chat_id.0)
            .await
            .unwrap_or(0)
    } else {
        0
    };
    for (idx, chunk) in chunks.iter().enumerate() {
        let sent = send_html_single(
            bot,
            &state.metrics,
            chat_id,
            thread_id,
            if idx == 0 { reply_to } else { None },
            chunk,
            true,
        )
        .await?;
        if seconds > 0 && (sent.chat.is_group() || sent.chat.is_supergroup()) {
            let root = group_root.get_or_insert(sent.id);
            if let Err(err) = schedule_linked_message_cleanup(
                bot,
                state,
                chat_id,
                sent.id,
                std::time::Duration::from_secs(seconds),
                trigger_id,
                Some(*root),
            )
            .await
            {
                warn!(
                    chat_id = chat_id.0,
                    error_kind = err.kind_str(),
                    "could not schedule linked bot message cleanup"
                );
            }
        }
    }
    crate::bot::mark_active_command_delivered(&state.metrics);
    Ok(())
}

pub async fn send_event_notice(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: impl Into<Option<MessageId>>,
    kind: EventNotice,
    text: &str,
) -> AppResult<()> {
    let sent = send_html_single(
        bot,
        &state.metrics,
        chat_id,
        thread_id,
        reply_to.into(),
        text,
        false,
    )
    .await?;
    let policy = kind.policy();
    if sent.chat.is_group() || sent.chat.is_supergroup() {
        let chat_secs = state
            .chat_settings()
            .auto_cleanup_secs(chat_id.0)
            .await
            .unwrap_or(0);
        let ttl_secs = if chat_secs > 0 {
            if let Some(fixed) = policy.fixed_ttl_secs {
                Some(fixed)
            } else {
                Some(
                    policy
                        .ttl_cap_secs
                        .map_or(chat_secs, |cap| chat_secs.min(cap)),
                )
            }
        } else {
            None
        };
        if let Some(secs) = ttl_secs
            && let Err(err) = schedule_message_cleanup(
                bot,
                state,
                chat_id,
                sent.id,
                std::time::Duration::from_secs(secs),
            )
            .await
        {
            warn!(
                chat_id = chat_id.0,
                error_kind = err.kind_str(),
                "could not schedule bot notice cleanup"
            );
        }
        replace_slot_message(
            bot,
            state,
            chat_id,
            sent.thread_id,
            thread_id,
            policy.key,
            sent.id,
            policy.min_visible_secs,
        )
        .await?;
    }
    Ok(())
}

/// State of a single in-memory aggregating notice slot per `(chat_id, norm_thread_id, slot_key)`.
#[derive(Debug, Clone)]
pub struct AggregatedSlotState {
    pub message_id: i32,
    pub started_at: std::time::Instant,
    pub blocks: Vec<NoticeBlock>,
}

/// One entry of an aggregated notice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoticeBlock {
    Line(String),
    Rating(RatingNotice),
}

impl From<String> for NoticeBlock {
    fn from(line: String) -> Self {
        Self::Line(line)
    }
}

/// Append `block` as the newest entry. A repeated line moves to the end, and votes for a
/// message that is already listed join its block.
fn push_notice_block(blocks: &mut Vec<NoticeBlock>, mut block: NoticeBlock, max_lines: usize) {
    let existing = blocks.iter().position(|old| match (old, &block) {
        (NoticeBlock::Rating(old), NoticeBlock::Rating(new)) => old.rated_id == new.rated_id,
        (old, new) => old == new,
    });
    if let Some(pos) = existing
        && let NoticeBlock::Rating(old) = blocks.remove(pos)
        && let NoticeBlock::Rating(new) = &mut block
    {
        new.votes.splice(0..0, old.votes);
        // A reaction has no post text when the chat does not archive messages.
        if !new.context_html.contains("<blockquote>") {
            new.context_html = old.context_html;
        }
    }
    blocks.push(block);
    let excess = blocks.len().saturating_sub(max_lines);
    blocks.drain(..excess);
}

fn format_aggregated_slot_html(blocks: &[NoticeBlock], footer: Option<&str>) -> String {
    let mut html = blocks
        .iter()
        .map(|block| match block {
            NoticeBlock::Line(line) => line.clone(),
            NoticeBlock::Rating(notice) => notice.to_html(),
        })
        .collect::<Vec<_>>()
        .join("\n");
    if let Some(footer) = footer
        && !footer.is_empty()
    {
        html.push('\n');
        html.push_str(footer);
    }
    html
}

/// Sends a single-slot notice or edits the existing fresh slot message in place to aggregate
/// bursts of fast events (such as `/reg` bursts or concurrent reputation votes) into one message.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn send_or_edit_aggregated_notice(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    trigger_msg_id: Option<MessageId>,
    kind: EventNotice,
    block: NoticeBlock,
    footer: Option<&str>,
    window_secs: u64,
    max_lines: usize,
    max_id_gap: i32,
    delete_trigger_after_secs: Option<u64>,
) -> AppResult<()> {
    let policy = kind.policy();
    let max_lines = max_lines.max(1);
    let norm_thread = thread_id.map_or(1, |t| t.0.0).max(1);
    let key = (chat_id.0, norm_thread, policy.key);

    let edit_candidate: Option<(i32, String)> = {
        let mut candidate = None;
        if let Some(mut entry) = state.aggregated_slots.get_mut(&key) {
            let fresh = entry.started_at.elapsed().as_secs() < window_secs;
            let near = trigger_msg_id
                .is_none_or(|tid| tid.0.abs_diff(entry.message_id) <= max_id_gap.unsigned_abs());
            if fresh && near {
                push_notice_block(&mut entry.blocks, block.clone(), max_lines);
                candidate = Some((
                    entry.message_id,
                    format_aggregated_slot_html(&entry.blocks, footer),
                ));
            }
        }
        candidate
    };

    let chat_secs = state
        .chat_settings()
        .auto_cleanup_secs(chat_id.0)
        .await
        .unwrap_or(0);
    let ttl_secs = if let Some(fixed) = policy.fixed_ttl_secs {
        Some(fixed)
    } else if chat_secs > 0 {
        Some(
            policy
                .ttl_cap_secs
                .map_or(chat_secs, |cap| chat_secs.min(cap)),
        )
    } else {
        None
    };

    let mut handled_via_edit = false;
    let mut final_msg_id = None;
    if let Some((msg_id, html)) = edit_candidate {
        let no_preview = LinkPreviewOptions {
            is_disabled: true,
            url: None,
            prefer_small_media: false,
            prefer_large_media: false,
            show_above_text: false,
        };
        match bot
            .edit_message_text(chat_id, MessageId(msg_id), &html)
            .parse_mode(ParseMode::Html)
            .link_preview_options(no_preview)
            .await
        {
            Ok(_) | Err(teloxide::RequestError::Api(teloxide::ApiError::MessageNotModified)) => {
                if let Some(secs) = ttl_secs {
                    let _ = schedule_message_cleanup(
                        bot,
                        state,
                        chat_id,
                        MessageId(msg_id),
                        std::time::Duration::from_secs(secs),
                    )
                    .await;
                }
                handled_via_edit = true;
                final_msg_id = Some(MessageId(msg_id));
            }
            Err(_) => {
                state.aggregated_slots.remove(&key);
            }
        }
    }

    if !handled_via_edit {
        let blocks = vec![block];
        let html = format_aggregated_slot_html(&blocks, footer);
        let sent =
            send_html_single(bot, &state.metrics, chat_id, thread_id, None, &html, false).await?;
        if sent.chat.is_group() || sent.chat.is_supergroup() {
            if let Some(secs) = ttl_secs
                && let Err(err) = schedule_message_cleanup(
                    bot,
                    state,
                    chat_id,
                    sent.id,
                    std::time::Duration::from_secs(secs),
                )
                .await
            {
                warn!(
                    chat_id = chat_id.0,
                    error_kind = err.kind_str(),
                    "could not schedule aggregated notice cleanup"
                );
            }
            replace_slot_message(
                bot,
                state,
                chat_id,
                sent.thread_id,
                thread_id,
                policy.key,
                sent.id,
                policy.min_visible_secs,
            )
            .await?;
            let actual_thread = sent.thread_id.map_or(1, |t| t.0.0).max(1);
            state.aggregated_slots.insert(
                (chat_id.0, actual_thread, policy.key),
                AggregatedSlotState {
                    message_id: sent.id.0,
                    started_at: std::time::Instant::now(),
                    blocks,
                },
            );
        }
        final_msg_id = Some(sent.id);
    }

    if let (Some(delay_secs), Some(tid)) = (delete_trigger_after_secs, trigger_msg_id)
        && final_msg_id != Some(tid)
        && chat_id.0 < 0
        && state
            .chat_settings()
            .delete_trigger_commands(chat_id.0)
            .await
            .unwrap_or(false)
    {
        let _ = schedule_message_cleanup(
            bot,
            state,
            chat_id,
            tid,
            std::time::Duration::from_secs(delay_secs),
        )
        .await;
    }

    Ok(())
}

/// Registers `message_id` in single-slot `(chat_id, thread_id, slot_key)` and schedules
/// immediate or `min_visible_secs`-delayed deletion of the previous message in that slot.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn replace_slot_message(
    bot: &AppBot,
    state: &AppState,
    chat_id: ChatId,
    sent_thread_id: Option<ThreadId>,
    expected_thread_id: Option<ThreadId>,
    slot_key: &str,
    message_id: MessageId,
    min_visible_secs: i32,
) -> AppResult<()> {
    let actual_thread = sent_thread_id.map_or(1, |id| id.0.0);
    if message_id.0 <= 0
        || expected_thread_id.is_some_and(|id| id.0.0 > 1 && id.0.0 != actual_thread)
    {
        return Ok(());
    }
    if let Some((previous, delay_secs)) = replace_event_notice(
        state.db.pool(),
        chat_id,
        actual_thread.max(1),
        slot_key,
        message_id,
        min_visible_secs,
    )
    .await?
    {
        if delay_secs <= 0 {
            if let Err(err) =
                delete_due_event_notices_with_state(bot, state, Some(chat_id), Some(previous)).await
            {
                warn!(
                    chat_id = chat_id.0,
                    error_kind = err.kind_str(),
                    "deferred cleanup of older bot notice failed"
                );
            }
        } else {
            spawn_message_cleanup(
                bot,
                state,
                chat_id,
                previous,
                std::time::Duration::from_secs(delay_secs as u64),
            );
        }
    }
    Ok(())
}

pub(crate) async fn replace_event_notice(
    pool: &PgPool,
    chat_id: ChatId,
    thread_id: i32,
    kind: &str,
    message_id: MessageId,
    min_visible_secs: i32,
) -> AppResult<Option<(MessageId, i64)>> {
    // Keep the newest ID even if two send requests return in reverse order.
    let previous = sqlx::query_as::<_, (i32, i64)>(
        "WITH previous AS (
             INSERT INTO bot_event_notices AS n (chat_id, thread_id, kind, message_id)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (chat_id, thread_id, kind) DO UPDATE SET
                 message_id = GREATEST(n.message_id, EXCLUDED.message_id),
                 sent_at = CASE WHEN n.message_id < EXCLUDED.message_id THEN EXCLUDED.sent_at ELSE n.sent_at END
             RETURNING OLD.message_id AS id, OLD.sent_at
         )
         INSERT INTO bot_event_notice_deletions (chat_id, message_id, expires_at, next_attempt_at)
         SELECT $1,
                LEAST(id, $4),
                (CASE WHEN id < $4 THEN sent_at ELSE NOW() END) + INTERVAL '48 hours',
                CASE
                    WHEN $5 > 0 THEN GREATEST(NOW(), (CASE WHEN id < $4 THEN sent_at ELSE NOW() END) + make_interval(secs => $5))
                    ELSE NOW()
                END
         FROM previous WHERE id <> $4
           AND (id > $4 OR sent_at > NOW() - INTERVAL '48 hours')
         ON CONFLICT (chat_id, message_id) DO UPDATE SET
             next_attempt_at = LEAST(bot_event_notice_deletions.next_attempt_at, EXCLUDED.next_attempt_at)
         WHERE NOT bot_event_notice_deletions.deleting
         RETURNING message_id,
                   GREATEST(0, CEIL(EXTRACT(EPOCH FROM (next_attempt_at - NOW()))))::bigint",
    )
    .bind(chat_id.0)
    .bind(thread_id)
    .bind(kind)
    .bind(message_id.0)
    .bind(f64::from(min_visible_secs.max(0)))
    .fetch_optional(pool)
    .await?;
    if let Some((_, delay)) = previous {
        wake_notice_cleanup_after_delay(u64::try_from(delay).unwrap_or(0));
    }
    Ok(previous.map(|(id, delay)| (MessageId(id), delay)))
}

pub async fn delete_event_notices(
    bot: &AppBot,
    metrics: &Metrics,
    pool: &PgPool,
    chat: Option<ChatId>,
) -> AppResult<()> {
    let (_, migrated_chats) =
        delete_due_event_notices_inner(bot, metrics, pool, chat, None).await?;
    for (old_chat_id, new_chat_id) in migrated_chats {
        info!(
            old_chat_id,
            new_chat_id, "stale notice cleanup hit MigrateToChatId (no AppState available)"
        );
    }
    Ok(())
}

pub(super) async fn delete_due_event_notices_with_state(
    bot: &AppBot,
    state: &AppState,
    chat: Option<ChatId>,
    message: Option<MessageId>,
) -> AppResult<()> {
    let (armed_triggers, mut migrated_chats) =
        delete_due_event_notices_inner(bot, &state.metrics, state.db.pool(), chat, message).await?;
    for (chat_id, trigger_id, delay_secs) in armed_triggers {
        let delay = std::time::Duration::from_secs(u64::try_from(delay_secs.max(0)).unwrap_or(0));
        spawn_message_cleanup(bot, state, chat_id, trigger_id, delay);
    }
    migrated_chats.sort_unstable();
    migrated_chats.dedup();
    for (old_chat_id, new_chat_id) in migrated_chats {
        info!(
            old_chat_id,
            new_chat_id, "notice cleanup hit MigrateToChatId; migrating chat state"
        );
        if let Err(err) =
            crate::bot::handlers::handle_chat_migration(state, old_chat_id, new_chat_id).await
        {
            warn!(
                old_chat_id,
                new_chat_id,
                error = %err,
                "handle_chat_migration failed after notice cleanup"
            );
        }
    }
    Ok(())
}

async fn arm_trigger_command_cleanup(
    pool: &PgPool,
    chat_id: ChatId,
    trigger_message_id: MessageId,
    trigger_delay_secs: i32,
) -> AppResult<bool> {
    if chat_id.0 >= 0 || trigger_message_id.0 <= 0 {
        return Ok(false);
    }
    let enabled: Option<bool> =
        sqlx::query_scalar("SELECT delete_trigger_commands FROM chats WHERE chat_id = $1")
            .bind(chat_id.0)
            .fetch_optional(pool)
            .await?;
    if !enabled.unwrap_or(false) {
        return Ok(false);
    }
    let delay = trigger_delay_secs.max(0);
    let inserted = sqlx::query(
        "INSERT INTO bot_event_notice_deletions
             (chat_id, message_id, next_attempt_at, expires_at, trigger_message_id, group_root_id, trigger_delay_secs, cancelled)
         VALUES ($1, $2, NOW() + make_interval(secs => $3), NOW() + INTERVAL '48 hours', NULL, NULL, 0, FALSE)
         ON CONFLICT (chat_id, message_id) DO UPDATE SET
             next_attempt_at = GREATEST(bot_event_notice_deletions.next_attempt_at, EXCLUDED.next_attempt_at),
             expires_at = EXCLUDED.expires_at
         WHERE NOT bot_event_notice_deletions.deleting AND NOT bot_event_notice_deletions.cancelled",
    )
    .bind(chat_id.0)
    .bind(trigger_message_id.0)
    .bind(f64::from(delay))
    .execute(pool)
    .await?
    .rows_affected()
        != 0;
    if inserted {
        wake_notice_cleanup_after_delay(u64::try_from(delay).unwrap_or(0));
    }
    Ok(inserted)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeleteFailureKind {
    Terminal(&'static str),
    Transient(&'static str, Option<std::time::Duration>),
}

fn classify_delete_error(err: &teloxide::RequestError) -> DeleteFailureKind {
    use DeleteFailureKind::{Terminal, Transient};
    use teloxide::{ApiError, RequestError};

    const TERMINAL_MESSAGES: [(&str, &str); 14] = [
        ("can't be deleted", "cant_be_deleted"),
        ("message to delete not found", "message_not_found"),
        ("not enough rights", "no_rights"),
        ("have no rights", "no_rights"),
        ("chat_admin_required", "no_rights"),
        ("chat not found", "chat_not_found"),
        ("peer_id_invalid", "peer_invalid"),
        ("message_id_invalid", "message_id_invalid"),
        ("message identifier is not specified", "message_id_invalid"),
        ("bot was kicked", "bot_kicked"),
        ("bot was blocked", "bot_blocked"),
        ("group chat was upgraded", "chat_upgraded"),
        ("group is deactivated", "group_deactivated"),
        ("user is deactivated", "user_deactivated"),
    ];

    match err {
        RequestError::Api(api) => match api {
            ApiError::MessageToDeleteNotFound => Terminal("message_not_found"),
            ApiError::MessageCantBeDeleted => Terminal("cant_be_deleted"),
            ApiError::BotKicked
            | ApiError::BotKickedFromSupergroup
            | ApiError::BotKickedFromChannel => Terminal("bot_kicked"),
            ApiError::BotBlocked => Terminal("bot_blocked"),
            ApiError::ChatNotFound => Terminal("chat_not_found"),
            ApiError::GroupDeactivated => Terminal("group_deactivated"),
            ApiError::UserDeactivated => Terminal("user_deactivated"),
            ApiError::Unknown(msg) => {
                let msg = msg.to_lowercase();
                TERMINAL_MESSAGES
                    .iter()
                    .find(|(needle, _)| msg.contains(needle))
                    .map_or(Transient("api_other", None), |&(_, reason)| {
                        Terminal(reason)
                    })
            }
            _ => Transient("api_other", None),
        },
        RequestError::RetryAfter(secs) => Transient("rate_limit", Some(secs.duration())),
        RequestError::Network(_) => Transient("network", None),
        _ => Transient("api_other", None),
    }
}

const DELETE_BACKOFF_SECS: [u64; 5] = [60, 300, 900, 3600, 10800];
const MAX_DELETE_ATTEMPTS: i16 = 6;

fn delete_backoff(attempts: i16, retry_after: Option<std::time::Duration>) -> std::time::Duration {
    let idx = usize::try_from(attempts.saturating_sub(1))
        .unwrap_or(0)
        .min(DELETE_BACKOFF_SECS.len() - 1);
    std::time::Duration::from_secs(DELETE_BACKOFF_SECS[idx]).max(retry_after.unwrap_or_default())
}

static NEXT_NOTICE_DUE_UNIX: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
static LAST_NOTICE_SYNC_UNIX: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
const NOTICE_RESYNC_SECS: i64 = 300;

pub fn wake_notice_cleanup_at(due_unix: i64) {
    NEXT_NOTICE_DUE_UNIX.fetch_min(due_unix, std::sync::atomic::Ordering::SeqCst);
}

pub fn notice_cleanup_due_now(now_unix: i64) -> bool {
    use std::sync::atomic::Ordering::SeqCst;
    now_unix >= NEXT_NOTICE_DUE_UNIX.load(SeqCst)
        || now_unix.saturating_sub(LAST_NOTICE_SYNC_UNIX.load(SeqCst)) >= NOTICE_RESYNC_SECS
}

pub(crate) fn wake_notice_cleanup_after_delay(delay_secs: u64) {
    let delay = i64::try_from(delay_secs).unwrap_or(i64::MAX);
    wake_notice_cleanup_at(Utc::now().timestamp().saturating_add(delay));
}

async fn sync_notice_cleanup_state(metrics: &Metrics, pool: &PgPool) -> AppResult<()> {
    use std::sync::atomic::Ordering::SeqCst;
    let previous = NEXT_NOTICE_DUE_UNIX.swap(i64::MAX, SeqCst);
    let row = sqlx::query_as::<_, (i64, Option<i64>)>(
        "SELECT COUNT(*)::BIGINT, EXTRACT(EPOCH FROM MIN(next_attempt_at))::BIGINT
         FROM bot_event_notice_deletions WHERE NOT cancelled",
    )
    .fetch_one(pool)
    .await;
    match row {
        Ok((count, next_due)) => {
            metrics.set_notice_deletions_pending(u64::try_from(count).unwrap_or(0));
            wake_notice_cleanup_at(next_due.unwrap_or(i64::MAX));
            LAST_NOTICE_SYNC_UNIX.store(Utc::now().timestamp(), SeqCst);
            Ok(())
        }
        Err(err) => {
            wake_notice_cleanup_at(previous);
            Err(err.into())
        }
    }
}

async fn delete_due_event_notices_inner(
    bot: &AppBot,
    metrics: &Metrics,
    pool: &PgPool,
    chat: Option<ChatId>,
    message: Option<MessageId>,
) -> AppResult<(Vec<(ChatId, MessageId, i32)>, Vec<(i64, i64)>)> {
    let mut armed_triggers = Vec::new();
    let mut migrated_chats = Vec::new();
    let chat_id = chat.map(|id| id.0);
    if chat_id.is_none() {
        sqlx::query("DELETE FROM bot_event_notice_deletions WHERE expires_at <= NOW()")
            .execute(pool)
            .await?;
    }
    let pending = sqlx::query_as::<_, (i64, i32, chrono::DateTime<Utc>, i16)>(
        "WITH due AS (
             SELECT chat_id, message_id FROM bot_event_notice_deletions
             WHERE next_attempt_at <= NOW() AND expires_at > NOW() AND NOT cancelled
               AND ($1::BIGINT IS NULL OR chat_id = $1)
               AND ($3::INTEGER IS NULL OR message_id = $3)
             ORDER BY next_attempt_at LIMIT $2 FOR UPDATE SKIP LOCKED
         )
         UPDATE bot_event_notice_deletions d
         SET next_attempt_at = NOW() + INTERVAL '5 minutes', deleting = TRUE
         FROM due WHERE (d.chat_id, d.message_id) = (due.chat_id, due.message_id)
         RETURNING d.chat_id, d.message_id, d.next_attempt_at, d.attempts",
    )
    .bind(chat_id)
    .bind(if chat_id.is_some() { 1_i64 } else { 10 })
    .bind(message.map(|id| id.0))
    .fetch_all(pool)
    .await?;

    for (chat_id, message_id, claimed_until, previous_attempts) in pending {
        let deleted = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            bot.delete_message(ChatId(chat_id), MessageId(message_id)),
        )
        .await;
        let failure = match deleted {
            Ok(Ok(_)) => None,
            Ok(Err(teloxide::RequestError::MigrateToChatId(new_id))) => {
                migrated_chats.push((chat_id, new_id.0));
                None
            }
            Ok(Err(err)) => {
                let kind = classify_delete_error(&err);
                if matches!(kind, DeleteFailureKind::Transient(..)) {
                    metrics.record_telegram_error(&err);
                }
                Some(kind)
            }
            Err(_) => Some(DeleteFailureKind::Transient("timeout", None)),
        };
        match failure {
            None => {
                finish_notice_deletion(
                    pool,
                    chat_id,
                    message_id,
                    claimed_until,
                    &mut armed_triggers,
                )
                .await?;
                metrics.record_cleanup_deleted(1);
            }
            Some(DeleteFailureKind::Terminal(reason)) => {
                finish_notice_deletion(
                    pool,
                    chat_id,
                    message_id,
                    claimed_until,
                    &mut armed_triggers,
                )
                .await?;
                metrics.record_cleanup_cancelled();
                tracing::debug!(
                    chat_id,
                    message_id,
                    reason,
                    "dropping un-deletable bot notice"
                );
            }
            Some(DeleteFailureKind::Transient(class, retry_after)) => {
                let attempts = previous_attempts.saturating_add(1);
                retry_or_abandon_notice_deletion(
                    metrics,
                    pool,
                    chat_id,
                    message_id,
                    claimed_until,
                    attempts,
                    class,
                    retry_after,
                    &mut armed_triggers,
                )
                .await?;
            }
        }
    }
    if chat.is_none() && message.is_none() {
        sync_notice_cleanup_state(metrics, pool).await?;
    }
    Ok((armed_triggers, migrated_chats))
}

async fn finish_notice_deletion(
    pool: &PgPool,
    chat_id: i64,
    message_id: i32,
    claimed_until: chrono::DateTime<Utc>,
    armed_triggers: &mut Vec<(ChatId, MessageId, i32)>,
) -> AppResult<()> {
    let _ = finish_notice_deletion_returning_cancelled(
        pool,
        chat_id,
        message_id,
        claimed_until,
        armed_triggers,
    )
    .await?;
    Ok(())
}

async fn finish_notice_deletion_returning_cancelled(
    pool: &PgPool,
    chat_id: i64,
    message_id: i32,
    claimed_until: chrono::DateTime<Utc>,
    armed_triggers: &mut Vec<(ChatId, MessageId, i32)>,
) -> AppResult<Option<bool>> {
    sqlx::query("DELETE FROM bot_event_notices WHERE chat_id = $1 AND message_id = $2")
        .bind(chat_id)
        .bind(message_id)
        .execute(pool)
        .await?;
    let deleted_row = sqlx::query_as::<_, (Option<i32>, i32, bool)>(
        "DELETE FROM bot_event_notice_deletions
         WHERE chat_id = $1 AND message_id = $2 AND next_attempt_at = $3
         RETURNING trigger_message_id, trigger_delay_secs, cancelled",
    )
    .bind(chat_id)
    .bind(message_id)
    .bind(claimed_until)
    .fetch_optional(pool)
    .await?;
    let cancelled = deleted_row.as_ref().map(|&(_, _, c)| c);
    if let Some((Some(trigger_id), delay_secs, false)) = deleted_row {
        let remaining: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1 FROM bot_event_notice_deletions
                 WHERE chat_id = $1 AND trigger_message_id = $2
             )",
        )
        .bind(chat_id)
        .bind(trigger_id)
        .fetch_one(pool)
        .await?;
        if !remaining
            && arm_trigger_command_cleanup(pool, ChatId(chat_id), MessageId(trigger_id), delay_secs)
                .await?
        {
            armed_triggers.push((ChatId(chat_id), MessageId(trigger_id), delay_secs));
        }
    }
    Ok(cancelled)
}

#[allow(clippy::too_many_arguments)]
async fn retry_or_abandon_notice_deletion(
    metrics: &Metrics,
    pool: &PgPool,
    chat_id: i64,
    message_id: i32,
    claimed_until: chrono::DateTime<Utc>,
    attempts: i16,
    class: &'static str,
    retry_after: Option<std::time::Duration>,
    armed_triggers: &mut Vec<(ChatId, MessageId, i32)>,
) -> AppResult<()> {
    if attempts >= MAX_DELETE_ATTEMPTS {
        let cancelled = finish_notice_deletion_returning_cancelled(
            pool,
            chat_id,
            message_id,
            claimed_until,
            armed_triggers,
        )
        .await?;
        if cancelled == Some(false) {
            metrics.record_cleanup_cancelled();
            warn!(
                event = "notice_deletion_abandoned",
                chat_id,
                message_id,
                attempts,
                error_class = class,
                "abandoning bot notice deletion"
            );
        }
        return Ok(());
    }

    let backoff = delete_backoff(attempts, retry_after);
    let updated = sqlx::query(
        "UPDATE bot_event_notice_deletions
         SET attempts = $4, last_error_class = $5, deleting = FALSE,
             next_attempt_at = NOW() + make_interval(secs => $6)
         WHERE chat_id = $1 AND message_id = $2 AND next_attempt_at = $3 AND NOT cancelled",
    )
    .bind(chat_id)
    .bind(message_id)
    .bind(claimed_until)
    .bind(attempts)
    .bind(class)
    .bind(backoff.as_secs_f64())
    .execute(pool)
    .await?
    .rows_affected();
    if updated != 0 {
        wake_notice_cleanup_after_delay(backoff.as_secs());
    } else {
        sqlx::query(
            "DELETE FROM bot_event_notice_deletions
             WHERE chat_id = $1 AND message_id = $2 AND next_attempt_at = $3 AND cancelled",
        )
        .bind(chat_id)
        .bind(message_id)
        .bind(claimed_until)
        .execute(pool)
        .await?;
    }
    Ok(())
}

/// Timeout for a Bot API 10.2 ephemeral `sendMessage` request.
pub(super) const EPHEMERAL_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// TTL for a shareable ephemeral snapshot ("📢 Показать в чат"): 15 minutes.
pub const SHARE_SNAPSHOT_TTL: std::time::Duration = std::time::Duration::from_secs(15 * 60);

#[derive(Debug, Clone)]
pub struct ShareSnapshot {
    pub chat_id: i64,
    pub user_id: u64,
    pub author_label: String,
    pub html: String,
    summary: Option<(chrono::NaiveDate, chrono::DateTime<chrono::Utc>)>,
    pub ephemeral_message_id: Option<EphemeralMessageId>,
}

fn new_share_id() -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::Hasher;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let mut hasher = DefaultHasher::new();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or_default();
    hasher.write_u64(nanos);
    hasher.write_u64(SEQ.fetch_add(1, Ordering::Relaxed));
    hasher.write_u64(u64::from(std::process::id()));
    format!("{:08x}", (hasher.finish() & 0xffff_ffff) as u32)
}

/// Saves a snapshot for the "📢 Показать в чат" button (15m TTL) and returns its 8-hex id.
pub fn create_shareable_snapshot(
    state: &AppState,
    chat_id: ChatId,
    user_id: u64,
    author_label: &str,
    html: &str,
    summary: Option<&crate::features::ai_summary::SavedDailySummary>,
) -> String {
    let snapshot = ShareSnapshot {
        chat_id: chat_id.0,
        user_id,
        author_label: author_label.to_owned(),
        html: html.to_owned(),
        summary: summary.map(|s| (s.summary_date, s.created_at)),
        ephemeral_message_id: None,
    };
    loop {
        let id = new_share_id();
        if !state.share_snapshots.contains_key(&id) {
            state.share_snapshots.insert(id.clone(), snapshot);
            return id;
        }
    }
}

pub fn set_share_snapshot_ephemeral_id(
    state: &AppState,
    share_id: &str,
    ephemeral_message_id: EphemeralMessageId,
) {
    if let Some(mut snapshot) = state.share_snapshots.get(share_id) {
        snapshot.ephemeral_message_id = Some(ephemeral_message_id);
        state.share_snapshots.insert(share_id.to_owned(), snapshot);
    }
}

pub fn share_to_chat_button(share_id: &str) -> teloxide::types::InlineKeyboardButton {
    teloxide::types::InlineKeyboardButton::callback("📢 Показать в чат", format!("sh:{share_id}"))
}

/// Handles `sh:<8-hex-id>` callbacks: publishes the saved snapshot to the group chat once
/// with an author caption, automatically subject to the 7-minute auto-cleanup rule.
pub async fn handle_share_callback(
    bot: &AppBot,
    state: &AppState,
    q: &CallbackQuery,
) -> AppResult<()> {
    let data = q.data.as_deref().unwrap_or("");
    let Some(share_id) = data.strip_prefix("sh:") else {
        return Ok(());
    };
    let share_id = share_id.to_owned();
    let Some(msg) = q.regular_message() else {
        let _ = bot.answer_callback_query(q.id.clone()).await;
        return Ok(());
    };
    let Some(snapshot) = state.share_snapshots.get(&share_id) else {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Снимок устарел: живет 15 минут. Вызовите команду еще раз.")
            .show_alert(true)
            .await;
        if msg.chat.id.0 < 0 {
            let eph_res = bot
                .delete_ephemeral_message(msg.chat.id, q.from.id, EphemeralMessageId(msg.id.0))
                .timeout(EPHEMERAL_REQUEST_TIMEOUT)
                .await;
            if matches!(
                eph_res,
                Err(err) if matches!(err.request_error, teloxide::RequestError::Api(_))
            ) {
                let _ = bot.delete_message(msg.chat.id, msg.id).await;
            }
        } else {
            let _ = bot.delete_message(msg.chat.id, msg.id).await;
        }
        return Ok(());
    };
    if snapshot.chat_id != msg.chat.id.0 || snapshot.user_id != q.from.id.0 {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Этот снимок принадлежит другому пользователю.")
            .show_alert(true)
            .await;
        return Ok(());
    }
    if state.share_snapshots.remove(&share_id).is_none() {
        let _ = bot
            .answer_callback_query(q.id.clone())
            .text("Снимок уже был опубликован.")
            .show_alert(true)
            .await;
        return Ok(());
    }

    // A summary can be erased or regenerated during the lifetime of the button.
    // Only its header is cached; fetch the original revision or refuse to share.
    let mut html = snapshot.html;
    if let Some((date, created_at)) = snapshot.summary {
        let saved: Option<String> = sqlx::query_scalar(
            "SELECT html FROM public.chat_daily_summaries
             WHERE chat_id = $1 AND summary_date = $2 AND created_at = $3",
        )
        .bind(snapshot.chat_id)
        .bind(date)
        .bind(created_at)
        .fetch_optional(state.db.pool())
        .await?;
        let Some(body) = saved else {
            let _ = bot
                .answer_callback_query(q.id.clone())
                .text("Сводка удалена или обновлена. Вызовите /summary еще раз.")
                .show_alert(true)
                .await;
            return Ok(());
        };
        html.push_str(&body);
    }
    let author = escape_html(&snapshot.author_label);
    let captioned = format!("{html}\n\n<i>По запросу {author}</i>");
    send_content_html_keep_parent(bot, state, msg.chat.id, msg.thread_id, None, &captioned).await?;
    let _ = bot
        .answer_callback_query(q.id.clone())
        .text("📢 Опубликовано в чат.")
        .await;
    if msg.chat.id.0 < 0 {
        let eph_id = snapshot
            .ephemeral_message_id
            .unwrap_or(EphemeralMessageId(msg.id.0));
        let eph_res = bot
            .edit_ephemeral_message_text(msg.chat.id, q.from.id, eph_id)
            .text("✅ Опубликовано в чат.")
            .parse_mode(ParseMode::Html)
            .link_preview_options(LinkPreviewOptions {
                is_disabled: true,
                url: None,
                prefer_small_media: false,
                prefer_large_media: false,
                show_above_text: false,
            })
            .timeout(EPHEMERAL_REQUEST_TIMEOUT)
            .await;
        if matches!(
            eph_res,
            Err(err) if matches!(err.request_error, teloxide::RequestError::Api(_))
        ) {
            let _ = bot
                .edit_message_text(msg.chat.id, msg.id, "✅ Опубликовано в чат.")
                .await;
        }
    } else {
        let _ = bot
            .edit_message_text(msg.chat.id, msg.id, "✅ Опубликовано в чат.")
            .await;
    }
    Ok(())
}

#[cfg(test)]
mod notice_deletion_tests {
    use super::*;
    use std::time::Duration;
    use teloxide::{ApiError, RequestError};

    fn unknown(msg: &str) -> RequestError {
        RequestError::Api(ApiError::Unknown(msg.to_owned()))
    }

    #[test]
    fn classifies_delete_errors() {
        use DeleteFailureKind::{Terminal, Transient};
        assert_eq!(
            classify_delete_error(&unknown(
                "Bad Request: message can't be deleted for everyone"
            )),
            Terminal("cant_be_deleted")
        );
        assert_eq!(
            classify_delete_error(&unknown(
                "Bad Request: not enough rights to delete messages"
            )),
            Terminal("no_rights")
        );
        assert_eq!(
            classify_delete_error(&unknown("Bad Request: CHAT_ADMIN_REQUIRED")),
            Terminal("no_rights")
        );
        assert_eq!(
            classify_delete_error(&unknown("Internal Server Error")),
            Transient("api_other", None)
        );
        assert_eq!(
            classify_delete_error(&RequestError::RetryAfter(
                teloxide::types::Seconds::from_seconds(42)
            )),
            Transient("rate_limit", Some(Duration::from_secs(42)))
        );
    }

    #[test]
    fn classifies_network_error() {
        let err = reqwest::Client::new().get("https://[").build().unwrap_err();
        assert_eq!(
            classify_delete_error(&RequestError::Network(err.into())),
            DeleteFailureKind::Transient("network", None)
        );
    }

    #[test]
    fn backoff_steps_and_retry_after() {
        for (attempts, secs) in [
            (1, 60),
            (2, 300),
            (3, 900),
            (4, 3600),
            (5, 10800),
            (9, 10800),
        ] {
            assert_eq!(delete_backoff(attempts, None), Duration::from_secs(secs));
        }
        let long = Duration::from_secs(600);
        assert_eq!(delete_backoff(1, Some(long)), long);
        assert_eq!(
            delete_backoff(3, Some(Duration::from_secs(5))),
            Duration::from_secs(900)
        );
    }

    #[test]
    fn due_gate_wake_and_resync() {
        use std::sync::atomic::Ordering::SeqCst;
        LAST_NOTICE_SYNC_UNIX.store(1_000, SeqCst);
        NEXT_NOTICE_DUE_UNIX.store(i64::MAX, SeqCst);
        assert!(!notice_cleanup_due_now(1_000));
        assert!(!notice_cleanup_due_now(1_299));
        assert!(notice_cleanup_due_now(1_300));
        wake_notice_cleanup_at(1_150);
        wake_notice_cleanup_at(1_200);
        assert!(!notice_cleanup_due_now(1_149));
        assert!(notice_cleanup_due_now(1_150));
    }
}
