#[allow(unused_imports)]
use super::*;

/// Default thresholds for collapsing long jokes into `<blockquote expandable>`.
pub const DEFAULT_EXPANDABLE_HTML_MAX_CHARS: usize = 800;
pub const DEFAULT_EXPANDABLE_HTML_MAX_LINES: usize = 15;
pub const INTERACTIVE_PANEL_MIN_CLEANUP_SECS: u64 = 120;
/// Default auto-cleanup TTL (7 minutes) for content replies to group commands.
pub const CONTENT_AUTO_CLEANUP_SECS: u64 = 420;
/// Auto-cleanup TTL (1 hour) for evening daily summary digests in group chats.
pub const DAILY_SUMMARY_AUTO_CLEANUP_SECS: u64 = 3600;
/// Delay (20 seconds) AFTER a bot reply is deleted before deleting the trigger command.
pub const TRIGGER_CLEANUP_DELAY_SECS: i32 = 20;
const EXPANDABLE_BLOCKQUOTE_OPEN: &str = "<blockquote expandable>";
const EXPANDABLE_BLOCKQUOTE_CLOSE: &str = "</blockquote>";
const EXPANDABLE_WRAPPER_UTF16: usize =
    EXPANDABLE_BLOCKQUOTE_OPEN.len() + EXPANDABLE_BLOCKQUOTE_CLOSE.len();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollapseThresholds {
    pub max_chars: usize,
    pub max_lines: usize,
}

impl Default for CollapseThresholds {
    fn default() -> Self {
        Self {
            max_chars: DEFAULT_EXPANDABLE_HTML_MAX_CHARS,
            max_lines: DEFAULT_EXPANDABLE_HTML_MAX_LINES,
        }
    }
}

/// Send an HTML text message preserving Telegram Forum `message_thread_id`,
/// splitting cleanly on line boundaries when exceeding Telegram's 4096-char limit,
/// and retrying without thread_id if Telegram rejects General topic thread_id == 1.
pub async fn send_html(
    bot: &AppBot,
    metrics: &Metrics,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<teloxide::types::MessageId>,
    html: &str,
) -> AppResult<Message> {
    let chunks = split_telegram_html(html, MAX_TELEGRAM_HTML_UTF16);
    send_html_chunks(bot, metrics, chat_id, thread_id, reply_to, &chunks).await
}

/// Like [`send_html`] for long jokes:
/// collapses it into `<blockquote expandable>` above the thresholds and prepends
/// `<b>{title}:</b>` when the message does not already start with its own single-line
/// `<b>...</b>` heading. Short messages are sent unchanged without the title.
#[allow(clippy::too_many_arguments)]
pub async fn send_html_with_collapse_title(
    bot: &AppBot,
    metrics: &Metrics,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<teloxide::types::MessageId>,
    html: &str,
    collapse_title: Option<&str>,
    thresholds: CollapseThresholds,
) -> AppResult<Message> {
    let chunks = format_telegram_html_chunks_with_thresholds(
        html,
        collapse_title,
        MAX_TELEGRAM_HTML_UTF16,
        thresholds,
    );
    send_html_chunks(bot, metrics, chat_id, thread_id, reply_to, &chunks).await
}

async fn send_html_chunks(
    bot: &AppBot,
    metrics: &Metrics,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<teloxide::types::MessageId>,
    chunks: &[String],
) -> AppResult<Message> {
    let mut last_msg = None;
    for (idx, chunk) in chunks.iter().enumerate() {
        let r_to = if idx == 0 { reply_to } else { None };
        let msg = send_html_single(bot, metrics, chat_id, thread_id, r_to, chunk, true).await?;
        last_msg = Some(msg);
    }
    Ok(last_msg.expect("HTML splitting always yields at least 1 chunk"))
}

pub(super) async fn send_html_single(
    bot: &AppBot,
    metrics: &Metrics,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<teloxide::types::MessageId>,
    html: &str,
    allow_topic_fallback: bool,
) -> AppResult<Message> {
    send_html_single_with_markup(
        bot,
        metrics,
        chat_id,
        thread_id,
        reply_to,
        html,
        None,
        allow_topic_fallback,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn send_html_single_with_markup(
    bot: &AppBot,
    metrics: &Metrics,
    chat_id: ChatId,
    thread_id: Option<ThreadId>,
    reply_to: Option<teloxide::types::MessageId>,
    html: &str,
    reply_markup: Option<InlineKeyboardMarkup>,
    allow_topic_fallback: bool,
) -> AppResult<Message> {
    let no_preview = LinkPreviewOptions {
        is_disabled: true,
        url: None,
        prefer_small_media: false,
        prefer_large_media: false,
        show_above_text: false,
    };

    let build = |tid: Option<ThreadId>, kb: Option<InlineKeyboardMarkup>| {
        let mut req = bot
            .send_message(chat_id, html)
            .parse_mode(ParseMode::Html)
            .link_preview_options(no_preview.clone());
        if let Some(t) = tid {
            req = req.message_thread_id(t);
        }
        if let Some(r) = reply_to {
            req = req.reply_parameters(ReplyParameters::new(r).allow_sending_without_reply());
        }
        if let Some(m) = kb {
            req = req.reply_markup(m);
        }
        req
    };

    let started = std::time::Instant::now();
    let result = match build(thread_id, reply_markup.clone()).await {
        Ok(m) => Ok(m),
        Err(err)
            if thread_id.is_some_and(|id| allow_topic_fallback || id.0.0 == 1)
                && is_thread_not_found(&err) =>
        {
            metrics.record_telegram_error(&err);
            debug!(error = %err, "retrying send_message without message_thread_id");
            Ok(build(None, reply_markup).await?)
        }
        Err(err) => Err(err.into()),
    };
    metrics.record_telegram_send_duration_ms(started.elapsed().as_millis() as u64);
    result
}

fn visible_html_stats(html: &str) -> (usize, usize) {
    let trimmed = html.trim_matches('\n');
    if trimmed.is_empty() {
        return (0, 0);
    }

    let mut chars = 0usize;
    let mut lines = 1usize;
    let mut iter = trimmed.chars();
    while let Some(ch) = iter.next() {
        match ch {
            '<' => {
                for tag_ch in iter.by_ref() {
                    if tag_ch == '>' {
                        break;
                    }
                }
            }
            '&' => {
                let mut lookahead = iter.clone();
                let mut closed = false;
                for (entity_len, entity_ch) in lookahead.by_ref().enumerate() {
                    if entity_ch == ';' && entity_len > 0 {
                        closed = true;
                        break;
                    }
                    if !(entity_ch.is_ascii_alphanumeric() || entity_ch == '#') || entity_len >= 10
                    {
                        break;
                    }
                }
                if closed {
                    iter = lookahead;
                }
                chars += 1;
            }
            '\n' => {
                lines += 1;
                chars += 1;
            }
            _ => {
                chars += 1;
            }
        }
    }
    (chars, lines)
}

fn has_block_tag(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    lower.contains("<blockquote") || lower.contains("<pre")
}

fn should_collapse_html(html: &str, thresholds: CollapseThresholds) -> bool {
    if has_block_tag(html) || (thresholds.max_chars == 0 && thresholds.max_lines == 0) {
        return false;
    }
    let (chars, lines) = visible_html_stats(html);
    (thresholds.max_chars > 0 && chars > thresholds.max_chars)
        || (thresholds.max_lines > 0 && lines > thresholds.max_lines)
}

fn split_leading_bold_header(html: &str) -> Option<(&str, &str)> {
    let (header, rest) = html.split_once("\n\n")?;
    let header = header.trim_matches('\n');
    let body = rest.trim_matches('\n');
    if body.is_empty()
        || header.contains('\n')
        || !header.starts_with("<b>")
        || !header.ends_with("</b>")
        || header.matches("<b>").count() != 1
        || header.matches("</b>").count() != 1
    {
        return None;
    }
    Some((header, body))
}

/// Format an HTML message for Telegram using default collapse thresholds (`800` chars / `15` lines).
pub fn format_telegram_html_chunks(html: &str, max_utf16: usize) -> Vec<String> {
    format_telegram_html_chunks_with_thresholds(
        html,
        None,
        max_utf16,
        CollapseThresholds::default(),
    )
}

/// Like [`format_telegram_html_chunks`], but when the message is collapsed and does not already
/// have a leading `<b>...</b>` heading, places `<b>{collapse_title}:</b>` above the quote.
pub fn format_telegram_html_chunks_with_title(
    html: &str,
    collapse_title: Option<&str>,
    max_utf16: usize,
) -> Vec<String> {
    format_telegram_html_chunks_with_thresholds(
        html,
        collapse_title,
        max_utf16,
        CollapseThresholds::default(),
    )
}

pub fn format_telegram_html_chunks_with_thresholds(
    html: &str,
    collapse_title: Option<&str>,
    max_utf16: usize,
    thresholds: CollapseThresholds,
) -> Vec<String> {
    let max_utf16 = max_utf16.max(64);
    if !should_collapse_html(html, thresholds) || max_utf16 <= EXPANDABLE_WRAPPER_UTF16 + 16 {
        return split_telegram_html(html, max_utf16);
    }

    let headed = if let Some((header, body)) = split_leading_bold_header(html) {
        Some((std::borrow::Cow::Borrowed(header), body))
    } else {
        collapse_title
            .map(|t| t.trim().trim_end_matches(':').trim_end())
            .filter(|t| !t.is_empty())
            .map(|title| {
                (
                    std::borrow::Cow::Owned(format!("<b>{}:</b>", escape_html(title))),
                    html.trim_matches('\n'),
                )
            })
    };

    if let Some((header, body)) = headed {
        let header_prefix_u16 =
            crate::features::ai_summary::estimate_telegram_utf16_len(&header) + 1;
        let chunk_budget = max_utf16.saturating_sub(EXPANDABLE_WRAPPER_UTF16 + header_prefix_u16);
        if chunk_budget >= 64 {
            return split_telegram_html(body, chunk_budget)
                .into_iter()
                .enumerate()
                .map(|(idx, chunk)| {
                    let trimmed = chunk.trim_matches('\n');
                    let wrapped = if trimmed.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "{EXPANDABLE_BLOCKQUOTE_OPEN}{trimmed}{EXPANDABLE_BLOCKQUOTE_CLOSE}"
                        )
                    };
                    if idx == 0 {
                        format!("{header}\n{wrapped}")
                    } else {
                        wrapped
                    }
                })
                .filter(|chunk| !chunk.is_empty())
                .collect();
        }
    }

    let trimmed_all = html.trim_matches('\n');
    let chunk_budget = max_utf16 - EXPANDABLE_WRAPPER_UTF16;
    split_telegram_html(trimmed_all, chunk_budget)
        .into_iter()
        .filter_map(|chunk| {
            let trimmed = chunk.trim_matches('\n');
            if trimmed.is_empty() {
                None
            } else {
                Some(format!(
                    "{EXPANDABLE_BLOCKQUOTE_OPEN}{trimmed}{EXPANDABLE_BLOCKQUOTE_CLOSE}"
                ))
            }
        })
        .collect()
}

enum HtmlUnit<'a> {
    Line(&'a str),
    Blockquote {
        open_tag: &'a str,
        inner: &'a str,
        full: &'a str,
    },
}

fn find_blockquote_open_end(s: &str) -> Option<usize> {
    let prefix = s.get(..11)?;
    if !prefix.eq_ignore_ascii_case("<blockquote") {
        return None;
    }
    let next = s.as_bytes().get(11)?;
    if !matches!(next, b'>' | b' ' | b'\t' | b'\r' | b'\n') {
        return None;
    }
    let close = s[11..].find('>')?;
    Some(11 + close + 1)
}

fn find_matching_blockquote_close(s: &str, start: usize) -> Option<(usize, usize)> {
    const CLOSE_TAG: &str = "</blockquote>";
    let mut depth = 1usize;
    let mut i = start;
    while i < s.len() {
        let rel_lt = s[i..].find('<')?;
        let pos = i + rel_lt;
        let rest = &s[pos..];
        if let Some(open_end) = find_blockquote_open_end(rest) {
            depth += 1;
            i = pos + open_end;
            continue;
        }
        if rest
            .get(..CLOSE_TAG.len())
            .is_some_and(|tag| tag.eq_ignore_ascii_case(CLOSE_TAG))
        {
            depth -= 1;
            let close_end = pos + CLOSE_TAG.len();
            if depth == 0 {
                return Some((pos, close_end));
            }
            i = close_end;
            continue;
        }
        i = pos + 1;
    }
    None
}

fn parse_html_units(html: &str) -> Vec<HtmlUnit<'_>> {
    let mut units = Vec::new();
    let mut pos = 0usize;
    while pos <= html.len() {
        let rest = &html[pos..];
        if let Some(open_end) = find_blockquote_open_end(rest)
            && let Some((close_start, close_end)) = find_matching_blockquote_close(rest, open_end)
            && (close_end == rest.len() || rest.as_bytes()[close_end] == b'\n')
        {
            units.push(HtmlUnit::Blockquote {
                open_tag: &rest[..open_end],
                inner: &rest[open_end..close_start],
                full: &rest[..close_end],
            });
            pos += close_end;
            if pos == html.len() {
                break;
            }
            // Consume the single newline separating this blockquote from the next unit.
            pos += 1;
            continue;
        }

        if let Some(nl) = rest.find('\n') {
            units.push(HtmlUnit::Line(&rest[..nl]));
            pos += nl + 1;
        } else {
            units.push(HtmlUnit::Line(rest));
            break;
        }
    }
    units
}

fn parse_inline_tag_token(tag: &str) -> Option<(bool, String)> {
    let inner = tag.strip_prefix('<')?.strip_suffix('>')?.trim();
    if inner.is_empty() || inner.ends_with('/') {
        return None;
    }
    let (is_closing, rest) = match inner.strip_prefix('/') {
        Some(r) => (true, r.trim()),
        None => (false, inner),
    };
    let name: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect::<String>()
        .to_ascii_lowercase();
    if matches!(
        name.as_str(),
        "b" | "strong"
            | "i"
            | "em"
            | "u"
            | "ins"
            | "s"
            | "strike"
            | "del"
            | "code"
            | "pre"
            | "tg-spoiler"
            | "span"
            | "a"
    ) {
        Some((is_closing, name))
    } else {
        None
    }
}

fn push_oversized_html_line(
    line: &str,
    max_utf16: usize,
    chunks: &mut Vec<String>,
    current: &mut String,
    current_u16: &mut usize,
) {
    // Split on char boundaries while avoiding breaking inside `<...>` tags or `&...;` entities,
    // balancing open inline elements across chunk boundaries and counting visible UTF-16 only.
    let mut open_tags: Vec<(String, String)> = Vec::new();
    let flush_with_reopen = |chunks: &mut Vec<String>,
                             current: &mut String,
                             current_u16: &mut usize,
                             tags: &[(String, String)]| {
        for (name, _) in tags.iter().rev() {
            current.push_str("</");
            current.push_str(name);
            current.push('>');
        }
        chunks.push(std::mem::take(current));
        *current_u16 = 0;
        for (_, open_raw) in tags {
            current.push_str(open_raw);
        }
    };

    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '<' {
            let mut tag = String::from("<");
            for tag_ch in chars.by_ref() {
                tag.push(tag_ch);
                if tag_ch == '>' {
                    break;
                }
            }
            if let Some((is_closing, name)) = parse_inline_tag_token(&tag) {
                if is_closing {
                    if let Some(pos) = open_tags.iter().rposition(|(n, _)| n == &name) {
                        open_tags.remove(pos);
                    }
                } else {
                    open_tags.push((name, tag.clone()));
                }
            }
            current.push_str(&tag);
            continue;
        }

        if ch == '&' {
            let mut entity = String::from("&");
            let mut look = chars.clone();
            let mut closed = false;
            for (len, ech) in look.by_ref().enumerate() {
                entity.push(ech);
                if ech == ';' && len > 0 {
                    closed = true;
                    break;
                }
                if !(ech.is_ascii_alphanumeric() || ech == '#') || len >= 10 {
                    break;
                }
            }
            if closed {
                let decoded_u16 = crate::features::ai_summary::estimate_telegram_utf16_len(&entity);
                if *current_u16 + decoded_u16 > max_utf16 && !current.is_empty() {
                    flush_with_reopen(chunks, current, current_u16, &open_tags);
                }
                current.push_str(&entity);
                *current_u16 += decoded_u16;
                chars = look;
                continue;
            }
        }

        let ch_u16 = ch.len_utf16();
        if *current_u16 + ch_u16 > max_utf16 && !current.is_empty() {
            flush_with_reopen(chunks, current, current_u16, &open_tags);
        }
        current.push(ch);
        *current_u16 += ch_u16;
    }
}

/// Split an HTML message into chunks whose visible entity-parsed UTF-16 length does not exceed
/// `max_utf16`, preferring newline boundaries and keeping `<blockquote...>...</blockquote>`
/// blocks atomic whenever they fit. If a single blockquote exceeds `max_utf16`, its inner lines
/// are split while closing `</blockquote>` and reopening the same opening tag on each chunk.
pub fn split_telegram_html(html: &str, max_utf16: usize) -> Vec<String> {
    use crate::features::ai_summary::estimate_telegram_utf16_len;

    let max_utf16 = max_utf16.max(64);
    // Visible UTF-16 length is always <= UTF-8 byte length, so short messages skip scanning.
    if html.len() <= max_utf16 || estimate_telegram_utf16_len(html) <= max_utf16 {
        return vec![html.to_owned()];
    }

    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut current_u16 = 0usize;

    for unit in parse_html_units(html) {
        match unit {
            HtmlUnit::Line(line) => {
                let line_u16 = estimate_telegram_utf16_len(line);
                let sep_u16 = usize::from(!current.is_empty());

                if current_u16 + sep_u16 + line_u16 <= max_utf16 {
                    if !current.is_empty() {
                        current.push('\n');
                        current_u16 += 1;
                    }
                    current.push_str(line);
                    current_u16 += line_u16;
                    continue;
                }

                if !current.is_empty() {
                    chunks.push(std::mem::take(&mut current));
                    current_u16 = 0;
                }

                if line_u16 <= max_utf16 {
                    current.push_str(line);
                    current_u16 = line_u16;
                } else {
                    push_oversized_html_line(
                        line,
                        max_utf16,
                        &mut chunks,
                        &mut current,
                        &mut current_u16,
                    );
                }
            }
            HtmlUnit::Blockquote {
                open_tag,
                inner,
                full,
            } => {
                let block_u16 = estimate_telegram_utf16_len(full);
                let sep_u16 = usize::from(!current.is_empty());

                if current_u16 + sep_u16 + block_u16 <= max_utf16 {
                    if !current.is_empty() {
                        current.push('\n');
                        current_u16 += 1;
                    }
                    current.push_str(full);
                    current_u16 += block_u16;
                    continue;
                }

                if !current.is_empty() {
                    chunks.push(std::mem::take(&mut current));
                    current_u16 = 0;
                }

                if block_u16 <= max_utf16 {
                    current.push_str(full);
                    current_u16 = block_u16;
                } else {
                    for part in split_telegram_html(inner, max_utf16) {
                        chunks.push(format!("{open_tag}{part}</blockquote>"));
                    }
                }
            }
        }
    }

    if !current.is_empty() || chunks.is_empty() {
        chunks.push(current);
    }
    chunks
}
