//! Splitting oversized quote replies into a readable series of stickers.
//!
//! Privacy invariant: `QuoteSeriesSlice` and `QuoteSeriesChunk` store only
//! bubble indices, UTF-16 ranges and a continuation flag. Zero raw message
//! text is ever serialized into the pending-context JSON.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use image::RgbaImage;
use moka::sync::Cache;
use rand::RngExt;
use serde::{Deserialize, Serialize};
use teloxide::types::{MessageId, ThreadId};
use unicode_segmentation::UnicodeSegmentation;

use crate::bot::AppState;
use crate::bot::quote_handler::actions::StoredQuoteContext;
use crate::bot::quote_handler::render::collect_twemoji_texts;
use crate::render::{
    QuoteBackdrop, QuoteBubbleInput, QuoteBubbleStyle, QuoteEntity, QuoteLayoutInspection,
    QuoteLayoutPreset, QuoteOutputFormat, QuoteRenderJob, QuoteRenderer,
};

pub(super) const MAX_SPLIT_STICKERS: usize = 4;
pub(super) const OVERFLOW_CACHE_MAX_BYTES: u64 = 64 * 1024 * 1024;
pub(super) const OVERFLOW_CACHE_TTL_SECS: u64 = 600;

const TOKEN_ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
const TOKEN_LEN: usize = 10;

// ---------------------------------------------------------------------------
// Series descriptors (serialized into StoredQuoteContext, no raw text here)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct QuoteSeriesSlice {
    pub(super) bubble_idx: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) start_u16: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) end_u16: Option<usize>,
    #[serde(default)]
    pub(super) is_continuation: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) expected_u16_len: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct QuoteSeriesChunk {
    pub(super) slices: Vec<QuoteSeriesSlice>,
}

#[derive(Debug, Clone)]
pub(super) struct SplitQuotePlan {
    pub(super) chunks: Vec<QuoteSeriesChunk>,
    pub(super) rendered_bytes: Vec<Vec<u8>>,
}

// ---------------------------------------------------------------------------
// Pending overflow contexts
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub(super) struct PendingQuoteOverflow {
    pub(super) chat_id: i64,
    pub(super) thread_id: Option<ThreadId>,
    pub(super) reply_to: Option<MessageId>,
    /// Command caller in groups; None for anonymous admin or unknown sender.
    /// For DM chats this is the DM counterpart user id.
    pub(super) owner_user_id: Option<i64>,
    pub(super) command_msg_id: Option<MessageId>,
    pub(super) bubbles: Vec<QuoteBubbleInput>,
    pub(super) style: QuoteBubbleStyle,
    pub(super) backdrop: QuoteBackdrop,
    pub(super) show_role_badge: bool,
    pub(super) show_topic_badge: bool,
    pub(super) smart_crop: bool,
    pub(super) show_avatar: bool,
    pub(super) layout_preset: QuoteLayoutPreset,
    pub(super) stored_ctx: Option<StoredQuoteContext>,
    pub(super) source_message_id: Option<i32>,
    /// Precomputed rendered chunks plus their descriptors.
    pub(super) split_plan: Option<SplitQuotePlan>,
    pub(super) is_group: bool,
}

#[derive(Clone)]
pub(super) struct PendingQsOverflow {
    pub(super) chat_id: i64,
    pub(super) thread_id: Option<ThreadId>,
    pub(super) reply_to: Option<MessageId>,
    pub(super) source_message_id: Option<i32>,
    pub(super) chat_title: String,
    pub(super) emoji_list: Vec<String>,
    pub(super) author_user_id: Option<i64>,
    pub(super) style: QuoteBubbleStyle,
    pub(super) backdrop: QuoteBackdrop,
    pub(super) bubbles: Vec<QuoteBubbleInput>,
    pub(super) show_role_badge: bool,
    pub(super) show_topic_badge: bool,
    pub(super) smart_crop: bool,
    pub(super) show_avatar: bool,
    pub(super) layout_preset: QuoteLayoutPreset,
    pub(super) squeezed_webp: Vec<u8>,
    pub(super) split_webp_chunks: Option<Vec<Vec<u8>>>,
}

// ---------------------------------------------------------------------------
// Bounded overflow caches
// ---------------------------------------------------------------------------

static PENDING_QUOTE_OVERFLOWS: OnceLock<Cache<String, Arc<PendingQuoteOverflow>>> =
    OnceLock::new();
static PENDING_QS_OVERFLOWS: OnceLock<Cache<String, Arc<PendingQsOverflow>>> = OnceLock::new();

pub(super) fn pending_quote_overflows() -> &'static Cache<String, Arc<PendingQuoteOverflow>> {
    PENDING_QUOTE_OVERFLOWS.get_or_init(|| {
        Cache::builder()
            .max_capacity(OVERFLOW_CACHE_MAX_BYTES)
            .weigher(|_k: &String, v: &Arc<PendingQuoteOverflow>| estimate_quote_overflow_bytes(v))
            .time_to_live(Duration::from_secs(OVERFLOW_CACHE_TTL_SECS))
            .build()
    })
}

pub(super) fn pending_qs_overflows() -> &'static Cache<String, Arc<PendingQsOverflow>> {
    PENDING_QS_OVERFLOWS.get_or_init(|| {
        Cache::builder()
            .max_capacity(OVERFLOW_CACHE_MAX_BYTES)
            .weigher(|_k: &String, v: &Arc<PendingQsOverflow>| estimate_qs_overflow_bytes(v))
            .time_to_live(Duration::from_secs(OVERFLOW_CACHE_TTL_SECS))
            .build()
    })
}

fn estimate_bubbles_bytes(bubbles: &[QuoteBubbleInput]) -> u64 {
    let mut total = 0u64;
    for b in bubbles {
        total += b.text.len() as u64;
        total += b.sender_name.len() as u64;
        if let Some(img) = &b.avatar_rgba {
            total += u64::from(img.width()) * u64::from(img.height()) * 4;
        }
        if let Some(img) = &b.media_rgba {
            total += u64::from(img.width()) * u64::from(img.height()) * 4;
        }
        for img in &b.album_media {
            total += u64::from(img.width()) * u64::from(img.height()) * 4;
        }
        if let Some(status) = &b.emoji_status {
            let img = &status.image;
            total += u64::from(img.width()) * u64::from(img.height()) * 4;
        }
        for img in b.custom_emojis.values() {
            total += u64::from(img.width()) * u64::from(img.height()) * 4;
        }
        if let Some(reply) = &b.reply {
            total += reply.snippet.len() as u64;
            total += reply.author_name.len() as u64;
        }
        if let Some(topic) = &b.topic_name {
            total += topic.len() as u64;
        }
        if let Some(frag) = &b.quoted_fragment {
            total += frag.text.len() as u64;
        }
    }
    total
}

fn estimate_quote_overflow_bytes(v: &PendingQuoteOverflow) -> u32 {
    let mut total: u64 = estimate_bubbles_bytes(&v.bubbles);
    if let Some(plan) = &v.split_plan {
        for bytes in &plan.rendered_bytes {
            total = total.saturating_add(bytes.len() as u64);
        }
    }
    total.saturating_add(64).clamp(1, u32::MAX as u64) as u32
}

fn estimate_qs_overflow_bytes(v: &PendingQsOverflow) -> u32 {
    let mut total: u64 = estimate_bubbles_bytes(&v.bubbles);
    total = total.saturating_add(v.squeezed_webp.len() as u64);
    if let Some(chunks) = &v.split_webp_chunks {
        for chunk in chunks {
            total = total.saturating_add(chunk.len() as u64);
        }
    }
    for e in &v.emoji_list {
        total = total.saturating_add(e.len() as u64);
    }
    total.saturating_add(64).clamp(1, u32::MAX as u64) as u32
}

fn random_overflow_token() -> String {
    let mut rng = rand::rng();
    (0..TOKEN_LEN)
        .map(|_| TOKEN_ALPHABET[rng.random_range(0..TOKEN_ALPHABET.len())] as char)
        .collect()
}

pub(super) fn store_pending_quote_overflow(ctx: PendingQuoteOverflow) -> String {
    let token = random_overflow_token();
    pending_quote_overflows().insert(token.clone(), Arc::new(ctx));
    token
}

pub(super) fn take_pending_quote_overflow(token: &str) -> Option<Arc<PendingQuoteOverflow>> {
    pending_quote_overflows().remove(&token.to_string())
}

pub(super) fn peek_pending_quote_overflow(token: &str) -> Option<Arc<PendingQuoteOverflow>> {
    pending_quote_overflows().get(token)
}

pub(super) fn put_back_pending_quote_overflow(token: String, ctx: Arc<PendingQuoteOverflow>) {
    pending_quote_overflows().insert(token, ctx);
}

pub(super) fn store_pending_qs_overflow(ctx: PendingQsOverflow) -> String {
    let token = random_overflow_token();
    pending_qs_overflows().insert(token.clone(), Arc::new(ctx));
    token
}

pub(super) fn take_pending_qs_overflow(token: &str) -> Option<Arc<PendingQsOverflow>> {
    pending_qs_overflows().remove(&token.to_string())
}

pub(super) fn peek_pending_qs_overflow(token: &str) -> Option<Arc<PendingQsOverflow>> {
    pending_qs_overflows().get(token)
}

pub(super) fn put_back_pending_qs_overflow(token: String, ctx: Arc<PendingQsOverflow>) {
    pending_qs_overflows().insert(token, ctx);
}

pub(super) fn format_stickers_word(n: usize) -> &'static str {
    let n10 = n % 10;
    let n100 = n % 100;
    if n10 == 1 && n100 != 11 {
        "стикер"
    } else if (2..=4).contains(&n10) && !(11..=14).contains(&n100) {
        "стикера"
    } else {
        "стикеров"
    }
}

// ---------------------------------------------------------------------------
// UTF-16 safe text and entity helpers
// ---------------------------------------------------------------------------

fn u16_width(c: char) -> usize {
    usize::from(c as u32 >= 0x1_0000) + 1
}

pub(super) fn utf16_len(s: &str) -> usize {
    s.chars().map(u16_width).sum()
}

/// Maps a UTF-16 offset to a UTF-8 byte offset. A target landing strictly
/// inside a surrogate pair snaps to the end of that char, so the result is
/// always a valid UTF-8 boundary and never panics.
pub(super) fn utf16_to_byte_offset(s: &str, target_u16: usize) -> usize {
    let mut acc = 0usize;
    for (byte_idx, c) in s.char_indices() {
        let w = u16_width(c);
        if target_u16 <= acc {
            return byte_idx;
        }
        if target_u16 < acc + w {
            return byte_idx + c.len_utf8();
        }
        acc += w;
    }
    s.len()
}

/// Clamps every entity to [start_u16, end_u16], shifts offsets to the sliced
/// range and drops zero-length results.
pub(super) fn slice_entities_utf16(
    entities: &[QuoteEntity],
    start_u16: usize,
    end_u16: usize,
) -> Vec<QuoteEntity> {
    let mut out = Vec::with_capacity(entities.len());
    for e in entities {
        let s = e.offset_utf16.max(start_u16);
        let e_end = (e.offset_utf16 + e.length_utf16).min(end_u16);
        if e_end > s {
            let mut shifted = e.clone();
            shifted.offset_utf16 = s - start_u16;
            shifted.length_utf16 = e_end - s;
            out.push(shifted);
        }
    }
    out
}

fn trim_range(chars: &[char], u16_to_ci: &[usize], a: usize, b: usize) -> (usize, usize) {
    let mut a = a;
    let mut b = b;
    while a < b {
        let ci = u16_to_ci[a];
        if ci < chars.len() && chars[ci].is_whitespace() {
            a += u16_width(chars[ci]);
        } else {
            break;
        }
    }
    while a < b {
        let ci = u16_to_ci[b];
        if ci > 0 && chars[ci - 1].is_whitespace() {
            b -= u16_width(chars[ci - 1]);
        } else {
            break;
        }
    }
    (a, b)
}

/// Picks the best cut point inside [lo, hi] by breakpoint priority:
/// paragraph break, line break, sentence ending, whitespace, grapheme start.
/// Ties are broken by proximity to the target position.
fn best_cut_in_window(
    text: &str,
    chars: &[char],
    u16_of_char: &[usize],
    byte_to_u16: &[usize],
    target: usize,
    lo: usize,
    hi: usize,
) -> Option<usize> {
    let mut best: Option<(u8, isize, usize)> = None;
    let mut consider = |rank: u8, pos: usize| {
        if pos < lo || pos > hi {
            return;
        }
        let dist = (pos as isize - target as isize).abs();
        let better = match best {
            None => true,
            Some((br, bd, bp)) => (rank, dist, pos) < (br, bd, bp),
        };
        if better {
            best = Some((rank, dist, pos));
        }
    };

    for (i, &c) in chars.iter().enumerate() {
        if c == '\n' {
            consider(1, u16_of_char[i + 1]);
            if i + 1 < chars.len() && chars[i + 1] == '\n' {
                consider(0, u16_of_char[i + 2]);
            }
        }
        if matches!(c, '.' | '!' | '?' | '…') && i + 1 < chars.len() && chars[i + 1].is_whitespace()
        {
            consider(2, u16_of_char[i + 1]);
        }
        if c.is_whitespace() {
            consider(3, u16_of_char[i]);
        }
    }
    for (gb, _) in text.grapheme_indices(true) {
        consider(4, byte_to_u16[gb]);
    }

    best.map(|(_, _, pos)| pos)
}

/// Splits text into up to `parts` non-empty trimmed UTF-16 ranges that cover
/// the text in order. Cut points are chosen near the even targets inside a
/// window of roughly +-30 percent of the chunk length, preferring paragraph
/// breaks over line breaks over sentence endings over whitespace over
/// grapheme cluster boundaries. Ranges keep exact offsets into `text`.
pub(super) fn split_text_ranges_utf16(text: &str, parts: usize) -> Vec<(usize, usize)> {
    let total = utf16_len(text);
    if parts == 0 || total == 0 {
        return Vec::new();
    }
    let parts = parts.min(total);

    let chars: Vec<char> = text.chars().collect();
    let mut u16_of_char = Vec::with_capacity(chars.len() + 1);
    let mut acc = 0usize;
    for &c in &chars {
        u16_of_char.push(acc);
        acc += u16_width(c);
    }
    u16_of_char.push(acc);
    debug_assert_eq!(acc, total);

    let mut u16_to_ci = vec![chars.len(); total + 1];
    for (ci, &off) in u16_of_char.iter().enumerate() {
        u16_to_ci[off] = ci;
    }

    let mut byte_to_u16 = vec![0usize; text.len() + 1];
    let mut bacc = 0usize;
    for (bi, c) in text.char_indices() {
        let w = u16_width(c);
        for slot in byte_to_u16.iter_mut().skip(bi).take(c.len_utf8()) {
            *slot = bacc;
        }
        bacc += w;
    }
    byte_to_u16[text.len()] = bacc;

    let chunk_len = (total / parts).max(1);
    let window = (chunk_len * 3 / 10).max(1);

    let mut cuts: Vec<usize> = Vec::with_capacity(parts - 1);
    let mut start = 0usize;
    for i in 1..parts {
        if start + 1 >= total {
            break;
        }
        let target = total * i / parts;
        let lo = (start + 1).max(target.saturating_sub(window));
        let hi = (total - 1).min(target + window);
        let windowed = if lo <= hi {
            best_cut_in_window(text, &chars, &u16_of_char, &byte_to_u16, target, lo, hi)
        } else {
            None
        };
        let cut = match windowed {
            Some(cut) => cut,
            None => {
                // No breakpoint in the window: fall back to the nearest
                // grapheme cluster boundary strictly inside (start, total).
                let mut best: Option<(isize, usize)> = None;
                for (gb, _) in text.grapheme_indices(true) {
                    let pos = byte_to_u16[gb];
                    if pos > start && pos < total {
                        let dist = (pos as isize - target as isize).abs();
                        if best.is_none_or(|(bd, bp)| (dist, pos) < (bd, bp)) {
                            best = Some((dist, pos));
                        }
                    }
                }
                match best {
                    Some((_, pos)) => pos,
                    None => break,
                }
            }
        };
        cuts.push(cut);
        start = cut;
    }

    let mut ranges = Vec::with_capacity(parts);
    let mut s = 0usize;
    for &cut in &cuts {
        let trimmed = trim_range(&chars, &u16_to_ci, s, cut);
        if trimmed.1 > trimmed.0 {
            ranges.push(trimmed);
        }
        s = cut;
    }
    let trimmed = trim_range(&chars, &u16_to_ci, s, total);
    if trimmed.1 > trimmed.0 {
        ranges.push(trimmed);
    }
    ranges
}

// ---------------------------------------------------------------------------
// Deterministic series reconstruction
// ---------------------------------------------------------------------------

fn slice_to_bubble(
    bubbles: &[QuoteBubbleInput],
    slice: &QuoteSeriesSlice,
) -> Option<QuoteBubbleInput> {
    let src = bubbles.get(slice.bubble_idx)?;
    let mut bubble = src.clone();
    if slice.start_u16.is_some() || slice.end_u16.is_some() {
        let start_u16 = slice.start_u16.unwrap_or(0);
        let end_u16 = slice.end_u16.unwrap_or_else(|| utf16_len(&src.text));
        let byte_start = utf16_to_byte_offset(&src.text, start_u16);
        let byte_end = utf16_to_byte_offset(&src.text, end_u16);
        bubble.text = src.text[byte_start..byte_end].to_string();
        bubble.entities = slice_entities_utf16(&src.entities, start_u16, end_u16);
    }
    if slice.is_continuation {
        bubble.reply = None;
        bubble.quoted_fragment = None;
        bubble.media_rgba = None;
        bubble.album_media.clear();
        bubble.special = None;
        bubble.topic_name = None;
    }
    Some(bubble)
}

fn chunks_to_bubbles(
    bubbles: &[QuoteBubbleInput],
    chunks: &[QuoteSeriesChunk],
) -> Vec<Vec<QuoteBubbleInput>> {
    chunks
        .iter()
        .map(|chunk| {
            chunk
                .slices
                .iter()
                .filter_map(|slice| slice_to_bubble(bubbles, slice))
                .collect()
        })
        .collect()
}

pub(super) fn build_series_chunks_bubbles(
    bubbles: &[QuoteBubbleInput],
    chunks: &[QuoteSeriesChunk],
) -> Vec<Vec<QuoteBubbleInput>> {
    let drifted = chunks.iter().any(|chunk| {
        chunk.slices.is_empty()
            || chunk
                .slices
                .iter()
                .any(|slice| match bubbles.get(slice.bubble_idx) {
                    None => true,
                    Some(src) => slice
                        .expected_u16_len
                        .is_some_and(|expected| expected != utf16_len(&src.text)),
                })
    });

    if !drifted {
        return chunks_to_bubbles(bubbles, chunks);
    }

    let replanned_chunks = plan_series_chunks_for_k(bubbles, chunks.len()).unwrap_or_default();
    let built = chunks_to_bubbles(bubbles, &replanned_chunks);
    if built.is_empty() || built.iter().any(|chunk| chunk.is_empty()) {
        return vec![bubbles.to_vec()];
    }
    built
}

// ---------------------------------------------------------------------------
// Candidate chunk descriptor planning
// ---------------------------------------------------------------------------

fn bubble_text_weight(b: &QuoteBubbleInput) -> usize {
    b.text.chars().count()
}

fn estimate_visual_weight(b: &QuoteBubbleInput) -> usize {
    let mut w = bubble_text_weight(b);

    if b.reply.is_some() {
        w += 48;
    }
    if b.quoted_fragment.is_some() {
        w += 24;
    }
    if b.topic_name.is_some() {
        w += 16;
    }
    if b.media_rgba.is_some() {
        w += 32;
    }
    w += b.album_media.len() * 12;
    if b.special.is_some() {
        w += 24;
    }
    w
}

/// Contiguous balanced partition of the bubble sequence into exactly `k`
/// non-empty groups. Requires bubbles.len() >= k.
fn balanced_group_ranges(bubbles: &[QuoteBubbleInput], k: usize) -> Vec<(usize, usize)> {
    let n = bubbles.len();
    let weights: Vec<usize> = bubbles.iter().map(estimate_visual_weight).collect();
    let mut prefix: Vec<usize> = Vec::with_capacity(n + 1);
    let mut acc = 0usize;
    prefix.push(acc);
    for w in &weights {
        acc += w;
        prefix.push(acc);
    }
    let total = acc;

    let mut groups: Vec<(usize, usize)> = Vec::with_capacity(k);
    let mut start = 0usize;
    for i in 1..k {
        let target = total * i / k;
        // Leave at least one bubble for every remaining group.
        let limit = n - (k - i);
        let mut j = start + 1;
        while j < limit && prefix[j] < target {
            j += 1;
        }
        groups.push((start, j));
        start = j;
    }
    groups.push((start, n));
    groups
}

fn chunk_from_bubble_range(bubbles: &[QuoteBubbleInput], s: usize, e: usize) -> QuoteSeriesChunk {
    QuoteSeriesChunk {
        slices: (s..e)
            .map(|idx| QuoteSeriesSlice {
                bubble_idx: idx,
                start_u16: None,
                end_u16: None,
                is_continuation: false,
                expected_u16_len: Some(utf16_len(&bubbles[idx].text)),
            })
            .collect(),
    }
}

/// Case A refinement: split the heaviest bubble across two consecutive
/// chunks and balance the bubbles before and after it into the remaining
/// `k - 2` non-empty contiguous groups. Returns None when the split is not
/// possible so the caller falls back to plain balanced grouping.
fn split_heaviest_across_two_chunks(
    bubbles: &[QuoteBubbleInput],
    k: usize,
    heaviest: usize,
) -> Option<Vec<QuoteSeriesChunk>> {
    let left_count = heaviest;
    let right_count = bubbles.len().saturating_sub(heaviest + 1);
    let rest_groups = k - 2;
    if left_count + right_count < rest_groups {
        return None;
    }
    let mut left_k = rest_groups * left_count / (left_count + right_count);
    let mut right_k = rest_groups - left_k;
    if left_count > 0 && left_k == 0 {
        left_k = 1;
        right_k = rest_groups - left_k;
    }
    if right_count > 0 && right_k == 0 {
        right_k = 1;
        left_k = rest_groups - right_k;
    }
    if left_k > left_count {
        left_k = left_count;
        right_k = rest_groups - left_k;
    }
    if right_k > right_count {
        right_k = right_count;
        left_k = rest_groups - right_k;
    }
    if left_k + right_k != rest_groups
        || left_k > left_count
        || right_k > right_count
        || (left_count > 0 && left_k == 0)
        || (right_count > 0 && right_k == 0)
    {
        return None;
    }

    let text = &bubbles[heaviest].text;
    let ranges = split_text_ranges_utf16(text, 2);
    if ranges.len() != 2 {
        return None;
    }

    let mut chunks: Vec<QuoteSeriesChunk> = Vec::with_capacity(k);
    if left_k > 0 {
        for (s, e) in balanced_group_ranges(&bubbles[..left_count], left_k) {
            chunks.push(chunk_from_bubble_range(bubbles, s, e));
        }
    }
    for (i, (s, e)) in ranges.iter().enumerate() {
        chunks.push(QuoteSeriesChunk {
            slices: vec![QuoteSeriesSlice {
                bubble_idx: heaviest,
                start_u16: Some(*s),
                end_u16: Some(*e),
                is_continuation: i > 0,
                expected_u16_len: Some(utf16_len(text)),
            }],
        });
    }
    if right_k > 0 {
        for (s, e) in balanced_group_ranges(&bubbles[heaviest + 1..], right_k) {
            chunks.push(chunk_from_bubble_range(
                bubbles,
                heaviest + 1 + s,
                heaviest + 1 + e,
            ));
        }
    }
    Some(chunks)
}

pub(super) fn plan_series_chunks_for_k(
    bubbles: &[QuoteBubbleInput],
    k: usize,
) -> Option<Vec<QuoteSeriesChunk>> {
    if !(2..=MAX_SPLIT_STICKERS).contains(&k) || bubbles.is_empty() {
        return None;
    }

    // Case A: enough bubbles, keep every bubble intact and balanced.
    if bubbles.len() >= k {
        if k >= 3 {
            let total_weight: usize = bubbles.iter().map(estimate_visual_weight).sum();
            let heaviest = (0..bubbles.len()).fold(0, |acc, i| {
                if estimate_visual_weight(&bubbles[i]) > estimate_visual_weight(&bubbles[acc]) {
                    i
                } else {
                    acc
                }
            });
            if bubble_text_weight(&bubbles[heaviest]) >= 320
                && estimate_visual_weight(&bubbles[heaviest]) > 2 * (total_weight / k)
                && let Some(chunks) = split_heaviest_across_two_chunks(bubbles, k, heaviest)
            {
                return Some(chunks);
            }
        }
        let chunks = balanced_group_ranges(bubbles, k)
            .into_iter()
            .map(|(s, e)| chunk_from_bubble_range(bubbles, s, e))
            .collect();
        return Some(chunks);
    }

    // Case B: a single bubble, split its text into k parts.
    if bubbles.len() == 1 {
        let ranges = split_text_ranges_utf16(&bubbles[0].text, k);
        if ranges.len() < 2 {
            return None;
        }
        let chunks = ranges
            .into_iter()
            .enumerate()
            .map(|(i, (s, e))| QuoteSeriesChunk {
                slices: vec![QuoteSeriesSlice {
                    bubble_idx: 0,
                    start_u16: Some(s),
                    end_u16: Some(e),
                    is_continuation: i > 0,
                    expected_u16_len: Some(utf16_len(&bubbles[0].text)),
                }],
            })
            .collect();
        return Some(chunks);
    }

    // Case C: 1 < len < k, split the heaviest text bubble so that the total
    // number of chunks equals exactly k.
    let extra_parts = k - bubbles.len() + 1;
    let heaviest = (1..bubbles.len()).fold(0, |acc, i| {
        if bubble_text_weight(&bubbles[i]) > bubble_text_weight(&bubbles[acc]) {
            i
        } else {
            acc
        }
    });
    let ranges = split_text_ranges_utf16(&bubbles[heaviest].text, extra_parts);
    if ranges.len() < extra_parts {
        return None;
    }

    let mut chunks: Vec<QuoteSeriesChunk> = Vec::with_capacity(k);
    for (idx, _) in bubbles.iter().enumerate() {
        if idx == heaviest {
            for (i, (s, e)) in ranges.iter().enumerate() {
                chunks.push(QuoteSeriesChunk {
                    slices: vec![QuoteSeriesSlice {
                        bubble_idx: idx,
                        start_u16: Some(*s),
                        end_u16: Some(*e),
                        is_continuation: i > 0,
                        expected_u16_len: Some(utf16_len(&bubbles[idx].text)),
                    }],
                });
            }
        } else {
            chunks.push(QuoteSeriesChunk {
                slices: vec![QuoteSeriesSlice {
                    bubble_idx: idx,
                    start_u16: None,
                    end_u16: None,
                    is_continuation: false,
                    expected_u16_len: Some(utf16_len(&bubbles[idx].text)),
                }],
            });
        }
    }
    Some(chunks)
}

// ---------------------------------------------------------------------------
// Async readability-verified planner
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
async fn render_with_inspection(
    renderer: &QuoteRenderer,
    bubbles: Vec<QuoteBubbleInput>,
    style: QuoteBubbleStyle,
    layout_preset: QuoteLayoutPreset,
    show_role_badge: bool,
    show_topic_badge: bool,
    smart_crop: bool,
    show_avatar: bool,
    exact_512_edge: bool,
    scale: f32,
    twemoji_map: HashMap<String, Arc<RgbaImage>>,
) -> Result<(crate::render::RenderedQuote, QuoteLayoutInspection), crate::error::AppError> {
    let job = QuoteRenderJob {
        messages: bubbles,
        scale: scale.clamp(1.0, 4.0),
        style,
        output_format: QuoteOutputFormat::WebpSticker { exact_512_edge },
        show_role_badge,
        show_topic_badge,
        smart_crop,
        show_avatar,
        layout_preset,
        twemoji_map,
    };
    renderer.render_inspected(job).await
}

/// Returns the smallest k in 2..=MAX_SPLIT_STICKERS for which every chunk
/// passes the readability inspection, together with the rendered sticker
/// bytes. None when no k works.
#[allow(clippy::too_many_arguments)]
pub(super) async fn plan_readable_split(
    state: &AppState,
    bubbles: &[QuoteBubbleInput],
    style: QuoteBubbleStyle,
    show_role_badge: bool,
    show_topic_badge: bool,
    smart_crop: bool,
    show_avatar: bool,
    layout_preset: QuoteLayoutPreset,
    exact_512_edge: bool,
) -> Option<SplitQuotePlan> {
    if bubbles.is_empty() {
        return None;
    }

    // Prefetch the twemoji map once for the whole planning pass.
    let twemoji_texts = collect_twemoji_texts(bubbles);
    let twemoji_map = state
        .assets
        .prefetch_twemojis_for_texts(twemoji_texts)
        .await;
    let scale = state.cfg.quotes.default_scale.clamp(1.0, 4.0);

    for k in 2..=MAX_SPLIT_STICKERS {
        let Some(chunks) = plan_series_chunks_for_k(bubbles, k) else {
            continue;
        };
        let chunk_bubbles = build_series_chunks_bubbles(bubbles, &chunks);
        let mut rendered_bytes: Vec<Vec<u8>> = Vec::with_capacity(chunk_bubbles.len());
        let mut every_chunk_fits = true;

        for cb in chunk_bubbles {
            let started = Instant::now();
            let res = render_with_inspection(
                &state.renderer,
                cb,
                style,
                layout_preset,
                show_role_badge,
                show_topic_badge,
                smart_crop,
                show_avatar,
                exact_512_edge,
                scale,
                twemoji_map.clone(),
            )
            .await;
            match res {
                Ok((quote, inspection)) => {
                    state
                        .metrics
                        .record_quote_render_ms(started.elapsed().as_millis() as u64);
                    if inspection.fits_readability_budget {
                        rendered_bytes.push(quote.bytes);
                    } else {
                        every_chunk_fits = false;
                        break;
                    }
                }
                Err(_) => {
                    state.metrics.record_quote_render_failure();
                    every_chunk_fits = false;
                    break;
                }
            }
        }

        if every_chunk_fits && rendered_bytes.len() == chunks.len() {
            return Some(SplitQuotePlan {
                chunks,
                rendered_bytes,
            });
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::{
        QuoteEntityKind, QuoteMediaKind, QuoteReplyPreview, QuoteRoleBadge, QuoteSpecialCard,
        QuoteStatusEmoji, QuotedFragment,
    };
    use image::Rgba;

    fn rgba_img() -> Arc<RgbaImage> {
        Arc::new(RgbaImage::from_pixel(2, 2, Rgba([120, 200, 90, 255])))
    }

    fn bubble_with(text: &str) -> QuoteBubbleInput {
        QuoteBubbleInput {
            sender_id: 42,
            sender_name: "Sanya".to_string(),
            role_badge: None,
            topic_name: None,
            avatar_rgba: Some(rgba_img()),
            emoji_status: None,
            text: text.to_string(),
            entities: Vec::new(),
            quoted_fragment: None,
            reply: None,
            media_rgba: Some(rgba_img()),
            media_kind: QuoteMediaKind::default(),
            album_media: Vec::new(),
            special: None,
            custom_emojis: HashMap::new(),
        }
    }

    #[test]
    fn random_token_shape() {
        let token = random_overflow_token();
        assert_eq!(token.len(), TOKEN_LEN);
        assert!(
            token
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        );
    }

    #[test]
    fn stickers_word_pluralization() {
        assert_eq!(format_stickers_word(1), "стикер");
        assert_eq!(format_stickers_word(2), "стикера");
        assert_eq!(format_stickers_word(4), "стикера");
        assert_eq!(format_stickers_word(5), "стикеров");
        assert_eq!(format_stickers_word(11), "стикеров");
        assert_eq!(format_stickers_word(21), "стикер");
    }

    #[test]
    fn utf16_len_and_offsets_handle_surrogate_pairs() {
        let s = "a\u{1f600}b";
        assert_eq!(utf16_len(s), 4);
        assert_eq!(utf16_to_byte_offset(s, 0), 0);
        assert_eq!(utf16_to_byte_offset(s, 1), 1);
        // Target lands inside the surrogate pair: snap to the char end.
        assert_eq!(utf16_to_byte_offset(s, 2), 5);
        assert_eq!(utf16_to_byte_offset(s, 3), 5);
        assert_eq!(utf16_to_byte_offset(s, 99), s.len());

        let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466}";
        assert_eq!(utf16_len(family), 11);
        assert_eq!(utf16_len("\u{1f600}\u{1f525}"), 4);
    }

    #[test]
    fn slices_entities_utf16_with_non_bmp_emojis() {
        let entities = vec![
            QuoteEntity {
                offset_utf16: 0,
                length_utf16: 2,
                kind: QuoteEntityKind::Bold,
            },
            QuoteEntity {
                offset_utf16: 1,
                length_utf16: 4,
                kind: QuoteEntityKind::Bold,
            },
            QuoteEntity {
                offset_utf16: 5,
                length_utf16: 2,
                kind: QuoteEntityKind::Bold,
            },
        ];

        // Text is "\u{1f525}\u{1f600}x": slice [2, 5) keeps only the tail of
        // the middle entity, the leading and trailing ones are dropped.
        let out = slice_entities_utf16(&entities, 2, 5);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].offset_utf16, 0);
        assert_eq!(out[0].length_utf16, 3);

        let out2 = slice_entities_utf16(&entities, 0, 4);
        assert_eq!(out2.len(), 2);
        assert_eq!(out2[0].offset_utf16, 0);
        assert_eq!(out2[0].length_utf16, 2);
        assert_eq!(out2[1].offset_utf16, 1);
        assert_eq!(out2[1].length_utf16, 3);
    }

    #[test]
    fn split_text_prefers_paragraph_breaks_and_trims() {
        let text = "aaa\n\nbbb\n\nccc";
        let ranges = split_text_ranges_utf16(text, 2);
        assert_eq!(ranges, vec![(0, 3), (5, 13)]);

        let b0 = utf16_to_byte_offset(text, ranges[0].0);
        let b1 = utf16_to_byte_offset(text, ranges[0].1);
        assert_eq!(&text[b0..b1], "aaa");

        let b2 = utf16_to_byte_offset(text, ranges[1].0);
        let b3 = utf16_to_byte_offset(text, ranges[1].1);
        assert_eq!(&text[b2..b3], "bbb\n\nccc");
    }

    #[test]
    fn split_text_prefers_sentence_endings() {
        let text = "One two. Three four. Five six.";
        let ranges = split_text_ranges_utf16(text, 3);
        assert_eq!(ranges, vec![(0, 8), (9, 20), (21, 30)]);

        let b0 = utf16_to_byte_offset(text, ranges[1].0);
        let b1 = utf16_to_byte_offset(text, ranges[1].1);
        assert_eq!(&text[b0..b1], "Three four.");
    }

    #[test]
    fn split_text_falls_back_to_whitespace_without_corrupting_offsets() {
        let text = "alpha beta gamma delta epsilon zeta eta theta";
        let total = utf16_len(text);
        let ranges = split_text_ranges_utf16(text, 3);
        assert_eq!(ranges.len(), 3);
        assert_eq!(ranges[0].0, 0);
        assert_eq!(ranges[ranges.len() - 1].1, total);

        let mut prev_end = 0usize;
        for &(a, b) in &ranges {
            assert!(b > a);
            assert!(a >= prev_end);
            prev_end = b;
            let ab = utf16_to_byte_offset(text, a);
            let bb = utf16_to_byte_offset(text, b);
            let piece = &text[ab..bb];
            assert_eq!(piece, piece.trim());
        }
    }

    #[test]
    fn split_text_never_breaks_inside_zwj_family_cluster() {
        let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466}";
        let ranges = split_text_ranges_utf16(family, 2);
        assert_eq!(ranges, vec![(0, 11)]);
        let byte_start = utf16_to_byte_offset(family, ranges[0].0);
        let byte_end = utf16_to_byte_offset(family, ranges[0].1);
        assert_eq!(&family[byte_start..byte_end], family);
    }

    #[test]
    fn split_text_aligns_ranges_to_grapheme_boundaries() {
        let text = "\u{1f525}\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466}\u{1f680}";
        let ranges = split_text_ranges_utf16(text, 3);
        assert_eq!(ranges, vec![(0, 2), (2, 13), (13, 15)]);
        let mut rebuilt = String::new();
        for &(a, b) in &ranges {
            let sa = utf16_to_byte_offset(text, a);
            let sb = utf16_to_byte_offset(text, b);
            rebuilt.push_str(&text[sa..sb]);
        }
        assert_eq!(rebuilt, text);
    }

    #[test]
    fn continuation_clears_metadata_and_keeps_identity() {
        let mut src = bubble_with("hello world, this is the text");
        src.topic_name = Some("General".to_string());
        src.reply = Some(QuoteReplyPreview {
            author_id: 7,
            author_name: "Bob".to_string(),
            snippet: "prev".to_string(),
        });
        src.quoted_fragment = Some(QuotedFragment {
            text: "frag".to_string(),
            entities: Vec::new(),
        });
        src.special = Some(QuoteSpecialCard::Service {
            text: "service".to_string(),
        });
        src.role_badge = Some(QuoteRoleBadge::admin("admin"));
        src.emoji_status = Some(QuoteStatusEmoji {
            image: rgba_img(),
            needs_repainting: false,
        });
        src.album_media.push(rgba_img());
        src.custom_emojis
            .insert("\u{1f525}".to_string(), rgba_img());
        src.entities = vec![
            QuoteEntity {
                offset_utf16: 0,
                length_utf16: 5,
                kind: QuoteEntityKind::Bold,
            },
            QuoteEntity {
                offset_utf16: 11,
                length_utf16: 3,
                kind: QuoteEntityKind::Bold,
            },
        ];

        let chunks = vec![QuoteSeriesChunk {
            slices: vec![QuoteSeriesSlice {
                bubble_idx: 0,
                start_u16: Some(0),
                end_u16: Some(11),
                is_continuation: true,
                expected_u16_len: Some(29),
            }],
        }];

        let built = build_series_chunks_bubbles(&[src], &chunks);
        assert_eq!(built.len(), 1);
        let b = &built[0][0];

        // Sliced text and shifted entities.
        assert_eq!(b.text, "hello world");
        assert_eq!(b.entities.len(), 1);
        assert_eq!(b.entities[0].offset_utf16, 0);
        assert_eq!(b.entities[0].length_utf16, 5);

        // Cleared duplicate metadata.
        assert!(b.reply.is_none());
        assert!(b.quoted_fragment.is_none());
        assert!(b.media_rgba.is_none());
        assert!(b.album_media.is_empty());
        assert!(b.special.is_none());
        assert!(b.topic_name.is_none());

        // Kept identity fields.
        assert_eq!(b.sender_id, 42);
        assert_eq!(b.sender_name, "Sanya");
        assert!(b.avatar_rgba.is_some());
        assert!(b.role_badge.is_some());
        assert!(b.emoji_status.is_some());
        assert!(!b.custom_emojis.is_empty());
    }

    #[test]
    fn partitions_multi_message_dialog_into_k_chunks() {
        let bubbles: Vec<QuoteBubbleInput> =
            (0..5).map(|i| bubble_with(&format!("msg {i}"))).collect();

        let chunks = plan_series_chunks_for_k(&bubbles, 3).expect("plan");
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks.iter().map(|c| c.slices.len()).sum::<usize>(), 5);
        for c in &chunks {
            for s in &c.slices {
                assert!(s.start_u16.is_none() && s.end_u16.is_none());
                assert!(!s.is_continuation);
            }
        }

        let rebuilt = build_series_chunks_bubbles(&bubbles, &chunks);
        let flat: Vec<String> = rebuilt.iter().flatten().map(|b| b.text.clone()).collect();
        assert_eq!(flat, vec!["msg 0", "msg 1", "msg 2", "msg 3", "msg 4"]);
    }

    #[test]
    fn case_a_splits_heaviest_bubble_when_k_at_least_3() {
        let huge_text = "a".repeat(400);
        let bubbles = vec![
            bubble_with("one"),
            bubble_with("two"),
            bubble_with(&huge_text),
            bubble_with("four"),
        ];

        let chunks = plan_series_chunks_for_k(&bubbles, 4).expect("plan");
        assert_eq!(chunks.len(), 4);

        // The huge bubble is split into two consecutive chunks.
        assert_eq!(chunks[1].slices.len(), 1);
        assert_eq!(chunks[1].slices[0].bubble_idx, 2);
        assert_eq!(chunks[1].slices[0].start_u16, Some(0));
        assert_eq!(chunks[1].slices[0].end_u16, Some(200));
        assert!(!chunks[1].slices[0].is_continuation);
        assert_eq!(chunks[2].slices.len(), 1);
        assert_eq!(chunks[2].slices[0].bubble_idx, 2);
        assert_eq!(chunks[2].slices[0].start_u16, Some(200));
        assert_eq!(chunks[2].slices[0].end_u16, Some(400));
        assert!(chunks[2].slices[0].is_continuation);

        // Short bubbles merged cleanly into the remaining two chunks.
        assert_eq!(
            chunks[0]
                .slices
                .iter()
                .map(|s| s.bubble_idx)
                .collect::<Vec<_>>(),
            vec![0, 1]
        );
        assert_eq!(
            chunks[3]
                .slices
                .iter()
                .map(|s| s.bubble_idx)
                .collect::<Vec<_>>(),
            vec![3]
        );

        let rebuilt = build_series_chunks_bubbles(&bubbles, &chunks);
        assert_eq!(rebuilt.len(), 4);
        for chunk in &rebuilt {
            assert!(!chunk.is_empty());
        }
        let texts: Vec<String> = rebuilt
            .iter()
            .map(|chunk| {
                chunk
                    .iter()
                    .map(|b| b.text.clone())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();
        assert_eq!(texts[0], "one two");
        assert_eq!(texts[1], huge_text[..200].to_string());
        assert_eq!(texts[2], huge_text[200..].to_string());
        assert_eq!(texts[3], "four");
    }

    #[test]
    fn build_series_replans_when_source_bubble_shortens() {
        let bubbles = vec![
            bubble_with("first message"),
            bubble_with("second message"),
            bubble_with("third message"),
        ];
        let chunks = plan_series_chunks_for_k(&bubbles, 3).expect("plan");
        assert_eq!(chunks.len(), 3);

        // Simulate an edited source bubble: the stored plan still expects the
        // old length while the source text shrank.
        let mut edited = bubbles.clone();
        edited[0].text = "short".to_string();
        let mut drifted = chunks.clone();
        drifted[0].slices[0].expected_u16_len = Some(999);

        let built = build_series_chunks_bubbles(&edited, &drifted);
        assert_eq!(built.len(), 3);
        for chunk in &built {
            assert!(!chunk.is_empty());
        }
        let texts: Vec<String> = built
            .iter()
            .map(|chunk| {
                chunk
                    .iter()
                    .map(|b| b.text.clone())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();
        assert_eq!(texts, vec!["short", "second message", "third message"]);
    }

    #[test]
    fn splits_single_long_bubble_into_parts() {
        let text = "first paragraph\n\nsecond paragraph\n\nthird paragraph";
        let bubbles = vec![bubble_with(text)];

        let chunks = plan_series_chunks_for_k(&bubbles, 3).expect("plan");
        assert_eq!(chunks.len(), 3);
        assert!(!chunks[0].slices[0].is_continuation);
        assert!(chunks[1].slices[0].is_continuation);
        assert!(chunks[2].slices[0].is_continuation);

        let rebuilt = build_series_chunks_bubbles(&bubbles, &chunks);
        assert_eq!(rebuilt[0][0].text, "first paragraph");
        assert_eq!(rebuilt[1][0].text, "second paragraph");
        assert_eq!(rebuilt[2][0].text, "third paragraph");
        assert!(rebuilt[0][0].media_rgba.is_some());
        assert!(rebuilt[1][0].media_rgba.is_none());
    }

    #[test]
    fn splits_heaviest_bubble_when_fewer_bubbles_than_k() {
        let small = bubble_with("hi");
        let big = bubble_with(&"long text ".repeat(10));
        let bubbles = vec![small, big];

        let chunks = plan_series_chunks_for_k(&bubbles, 4).expect("plan");
        assert_eq!(chunks.len(), 4);
        assert_eq!(chunks[0].slices[0].bubble_idx, 0);
        assert!(!chunks[0].slices[0].is_continuation);
        for chunk in chunks.iter().take(4).skip(1) {
            assert_eq!(chunk.slices[0].bubble_idx, 1);
        }
        assert!(!chunks[1].slices[0].is_continuation);
        assert!(chunks[2].slices[0].is_continuation);
        assert!(chunks[3].slices[0].is_continuation);

        let rebuilt = build_series_chunks_bubbles(&bubbles, &chunks);
        assert_eq!(rebuilt[0][0].text, "hi");
        assert!(rebuilt[1][0].media_rgba.is_some());
        assert!(rebuilt[2][0].media_rgba.is_none());
        assert!(rebuilt[3][0].media_rgba.is_none());
    }

    #[test]
    fn series_chunk_json_stores_no_raw_text() {
        let chunk = QuoteSeriesChunk {
            slices: vec![QuoteSeriesSlice {
                bubble_idx: 3,
                start_u16: Some(5),
                end_u16: Some(42),
                is_continuation: true,
                expected_u16_len: Some(42),
            }],
        };
        let json = serde_json::to_string(&chunk).expect("json");
        assert!(!json.contains("text"));
        assert!(json.contains("\"bubble_idx\":3"));
    }

    #[tokio::test]
    async fn huge_essay_stays_unreadable_for_every_k() {
        // Nine huge messages: no k in 2..=4 can produce readable stickers, so
        // the readability-verified plan must come back None. Rendering goes
        // through render_with_inspection directly, no AppState or DB needed.
        let essay = "\u{434}\u{43b}\u{438}\u{43d}\u{43d}\u{43e}\u{435} \u{43f}\u{440}\u{435}\u{434}\u{43b}\u{43e}\u{436}\u{435}\u{43d}\u{438}\u{435} \u{43f}\u{440}\u{43e} \u{432}\u{430}\u{436}\u{43d}\u{43e}\u{435} ".repeat(80);
        let bubbles: Vec<QuoteBubbleInput> = (0..9)
            .map(|i| {
                bubble_with(&format!(
                    "\u{441}\u{43e}\u{43e}\u{431}\u{449}\u{435}\u{43d}\u{438}\u{435} {i}. {essay}"
                ))
            })
            .collect();

        let renderer = QuoteRenderer::new(1);
        for k in 2..=MAX_SPLIT_STICKERS {
            let chunks = plan_series_chunks_for_k(&bubbles, k).expect("chunks");
            let mut every_chunk_fits = true;
            for cb in build_series_chunks_bubbles(&bubbles, &chunks) {
                let res = render_with_inspection(
                    &renderer,
                    cb,
                    QuoteBubbleStyle::default(),
                    QuoteLayoutPreset::default(),
                    false,
                    true,
                    true,
                    true,
                    true,
                    2.0,
                    HashMap::new(),
                )
                .await;
                let fits = res
                    .map(|(_, insp)| insp.fits_readability_budget)
                    .unwrap_or(false);
                if !fits {
                    every_chunk_fits = false;
                    break;
                }
            }
            assert!(
                !every_chunk_fits,
                "k = {k} unexpectedly fits the readability budget"
            );
        }
    }
}
