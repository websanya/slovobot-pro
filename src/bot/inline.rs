//! Inline mode (`@slovobot_pro_bot ...`), four layers:
//!
//! 1. `InlineRuntimeState` (layer 1): HMAC offset secret, public media cache,
//!    per-user rate limiter, quote sticker and quote draft caches (moka sync, RAM only).
//! 2. Pure parser (`parse_inline_mode`) + HMAC-signed pagination offsets.
//! 3. Readers (`read_public_media_page`, `read_anek_page`): database-only, no HTTP.
//! 4. teloxide handlers and result builders (`handle_inline_query`, guest mode,
//!    chosen inline results, inline callback queries).
//!
//! Privacy invariants:
//! - Telegram `InlineQuery` never provides the active group `chat_id`, so inline mode
//!   NEVER exposes private group messages or per-chat stickerpacks (the Gold Pool
//!   search lives inside the `/app` Mini App where `chat_id` is verified live).
//! - Guest queries (`answerGuestQuery`) reuse the same public pool readers, which
//!   closes the old `GIF_POOL_SCOPE=global` leak.
//! - Raw `q.query` text, quote bodies and draft/sticker tokens are never logged.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use moka::policy::EvictionPolicy;
use moka::sync::Cache as SyncCache;
use rand::Rng;
use sha2::{Digest, Sha256};

use teloxide::payloads::AnswerInlineQuerySetters;
use teloxide::prelude::*;
use teloxide::types::{
    CallbackQuery, ChosenInlineResult, FileId, InlineQuery, InlineQueryResult,
    InlineQueryResultArticle, InlineQueryResultCachedGif, InlineQueryResultCachedMpeg4Gif,
    InlineQueryResultCachedSticker, InlineQueryResultsButton, InlineQueryResultsButtonKind,
    InputMessageContent, InputMessageContentText, ParseMode, Update, User,
};
use tg_raw::BotApi10Ext;
use tracing::{Instrument, field, info_span, warn};

use crate::bot::{AppBot, AppState};
use crate::db::anek::{MAX_ANEK_SEED, SeededAnekRow, search_inline_aneks};
use crate::db::media_pool::{InlinePublicMediaRow, search_inline_public_media};
use crate::error::AppResult;
use crate::features::text::escape_html;
use crate::observability::{HandlerKind, UpdateKind};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Domain separator mixed into the bot token to derive the offset HMAC secret.
const OFFSET_SECRET_DOMAIN: &[u8] = b"slovobot-inline-offset-v1:";

/// Pagination offsets live for 600 seconds.
const INLINE_OFFSET_TTL_SECS: i64 = 600;

/// 25 inline requests per user per 10-second window.
const INLINE_RATE_LIMIT: u32 = 25;
const INLINE_RATE_WINDOW_SECS: u64 = 10;
const INLINE_RATE_WINDOW: Duration = Duration::from_secs(INLINE_RATE_WINDOW_SECS);

/// Quote drafts are single-use and expire after 1800 seconds.
const QUOTE_DRAFT_TTL_SECS: i64 = 1800;

const GIF_PAGE_SIZE: usize = 20;
const STICKER_PAGE_SIZE: usize = 20;
const ANEK_PAGE_SIZE: usize = 15;

const EMPTY_GIF_PREVIEW: usize = 6;
const EMPTY_ANEK_PREVIEW: usize = 4;
const FREE_TEXT_ANEK_LIMIT: usize = 6;

const MAX_INLINE_RESULTS: usize = 50;
const MAX_RESULT_ID_LEN: usize = 64;
const MAX_OFFSET_LEN: usize = 64;

const MAX_QUOTE_BODY_CHARS: usize = 500;
const MAX_ANEK_BODY_CHARS: usize = 3800;
const MAX_ANEK_TITLE_CHARS: usize = 64;
const MAX_ANEK_DESC_CHARS: usize = 120;
const MAX_QUOTE_TITLE_CHARS: usize = 60;

const MAX_SEARCH_TERMS: usize = 6;
const MAX_TERM_LEN: usize = 48;

const GIF_CACHE_TIME: u32 = 15;
const STICKER_CACHE_TIME: u32 = 15;
const ANEK_CACHE_TIME: u32 = 5;
const STICKER_EMPTY_CACHE_TIME: u32 = 5;

// ---------------------------------------------------------------------------
// Layer 1: runtime state
// ---------------------------------------------------------------------------

/// A quote sticker prepared through the inline draft flow, cached per owner.
#[derive(Clone, Debug)]
pub struct InlineCachedQuoteSticker {
    pub owner_user_id: u64,
    pub token: String,
    pub sticker_file_id: String,
    pub preview_title: String,
}

/// Single-use draft staged by the `q`/`qst` inline flows; consumed by `take_quote_draft`.
#[derive(Clone, Debug)]
pub struct InlineQuoteDraft {
    pub owner_user_id: u64,
    pub text: String,
    pub created_at_unix: i64,
}

/// All inline-mode RAM state. `AppState` holds this as `pub inline_state: Arc<InlineRuntimeState>`,
/// initialized once at startup with `InlineRuntimeState::new(&bot_token)`.
#[derive(Clone)]
pub struct InlineRuntimeState {
    offset_secret: [u8; 32],
    public_media_cache: SyncCache<String, Arc<Vec<InlinePublicMediaRow>>>,
    rate_limiter: SyncCache<u64, Arc<Mutex<(Instant, u32)>>>,
    quote_stickers: SyncCache<String, InlineCachedQuoteSticker>,
    quote_drafts: SyncCache<String, InlineQuoteDraft>,
    quote_draft_tokens_by_user: SyncCache<u64, Arc<Mutex<std::collections::VecDeque<String>>>>,
}

const MAX_DRAFTS_PER_USER: usize = 16;

impl InlineRuntimeState {
    /// Derives the offset HMAC secret as `sha256("slovobot-inline-offset-v1:" || bot_token)`
    /// so the secret is domain-separated and never derived from raw token bytes.
    pub fn new(bot_token: &str) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(OFFSET_SECRET_DOMAIN);
        hasher.update(bot_token.as_bytes());
        let digest = hasher.finalize();
        let mut offset_secret = [0_u8; 32];
        offset_secret.copy_from_slice(&digest);

        Self {
            offset_secret,
            public_media_cache: SyncCache::builder()
                .max_capacity(1024)
                .time_to_live(Duration::from_secs(15))
                .build(),
            rate_limiter: SyncCache::builder()
                .max_capacity(10_000)
                .time_to_live(Duration::from_secs(60))
                .eviction_policy(EvictionPolicy::lru())
                .build(),
            quote_stickers: SyncCache::builder()
                .max_capacity(2048)
                .time_to_live(Duration::from_secs(24 * 60 * 60))
                .build(),
            quote_drafts: SyncCache::builder()
                .max_capacity(4096)
                .time_to_live(Duration::from_secs(QUOTE_DRAFT_TTL_SECS as u64))
                .eviction_policy(EvictionPolicy::lru())
                .build(),
            quote_draft_tokens_by_user: SyncCache::builder()
                .max_capacity(4096)
                .time_to_live(Duration::from_secs(QUOTE_DRAFT_TTL_SECS as u64))
                .eviction_policy(EvictionPolicy::lru())
                .build(),
        }
    }

    /// Drops every cached public media page (call after pool edits).
    pub fn invalidate_public_cache(&self) {
        self.public_media_cache.invalidate_all();
    }

    /// Default cap: `INLINE_RATE_LIMIT` requests per `INLINE_RATE_WINDOW`.
    pub fn check_rate_limit(&self, user_id: u64) -> bool {
        self.check_rate_limit_with_cap(
            user_id,
            INLINE_RATE_LIMIT,
            INLINE_RATE_WINDOW,
            Instant::now(),
        )
    }

    /// Sliding-window counter per user. Returns `true` while the request is allowed.
    pub fn check_rate_limit_with_cap(
        &self,
        user_id: u64,
        limit: u32,
        window: Duration,
        now: Instant,
    ) -> bool {
        let slot = self
            .rate_limiter
            .get_with(user_id, || Arc::new(Mutex::new((now, 0_u32))));
        let Ok(mut guard) = slot.lock() else {
            // Poisoned lock: fail open, inline mode must never wedge.
            return true;
        };
        let (window_start, count) = &mut *guard;
        if now.saturating_duration_since(*window_start) >= window {
            *window_start = now;
            *count = 1;
            true
        } else if *count < limit {
            *count += 1;
            true
        } else {
            false
        }
    }

    /// Stages a single-use quote draft (capped per owner) and returns its 16-hex token.
    pub fn stage_quote_draft(&self, owner_user_id: u64, text: String) -> String {
        let token = random_hex16();
        let user_tokens = self.quote_draft_tokens_by_user.get_with(owner_user_id, || {
            Arc::new(Mutex::new(std::collections::VecDeque::new()))
        });
        if let Ok(mut queue) = user_tokens.lock() {
            while queue.len() >= MAX_DRAFTS_PER_USER {
                if let Some(evicted) = queue.pop_front() {
                    self.quote_drafts.remove(&evicted);
                }
            }
            queue.push_back(token.clone());
        }
        self.quote_drafts.insert(
            token.clone(),
            InlineQuoteDraft {
                owner_user_id,
                text,
                created_at_unix: now_unix(),
            },
        );
        token
    }

    /// Restores a previously consumed single-use quote draft after a busy/failed render.
    pub fn restore_quote_draft(&self, token: String, owner_user_id: u64, text: String) {
        self.quote_drafts.insert(
            token,
            InlineQuoteDraft {
                owner_user_id,
                text,
                created_at_unix: now_unix(),
            },
        );
    }

    /// Atomically consumes a draft: the owner gets the text exactly once.
    /// Foreign callers leave the draft intact; expired drafts are dropped.
    pub fn take_quote_draft(&self, token: &str, caller_user_id: u64) -> Option<String> {
        let draft = self.quote_drafts.get(token)?;
        if now_unix() - draft.created_at_unix > QUOTE_DRAFT_TTL_SECS {
            self.quote_drafts.remove(token);
            return None;
        }
        if draft.owner_user_id != caller_user_id {
            return None;
        }
        let removed = self.quote_drafts.remove(token)?;
        if removed.owner_user_id != caller_user_id
            || now_unix() - removed.created_at_unix > QUOTE_DRAFT_TTL_SECS
        {
            return None;
        }
        Some(removed.text)
    }

    /// Generates a fresh 16-hex token for a personal quote sticker.
    pub fn new_quote_token(&self) -> String {
        random_hex16()
    }

    /// Caches a quote sticker under a pre-allocated token and `txt:{owner}:{hash16}`.
    pub fn store_quote_sticker_with_token(
        &self,
        owner_user_id: u64,
        token: String,
        text: &str,
        sticker_file_id: String,
        preview_title: String,
    ) {
        let entry = InlineCachedQuoteSticker {
            owner_user_id,
            token: token.clone(),
            sticker_file_id,
            preview_title,
        };
        self.quote_stickers
            .insert(format!("tok:{token}"), entry.clone());
        self.quote_stickers
            .insert(format!("txt:{owner_user_id}:{}", text_hash16(text)), entry);
    }

    /// Caches a quote sticker under `tok:{token}` and `txt:{owner}:{hash16}` and
    /// returns the 16-hex token.
    pub fn store_quote_sticker(
        &self,
        owner_user_id: u64,
        text: &str,
        sticker_file_id: String,
        preview_title: String,
    ) -> String {
        let token = random_hex16();
        self.store_quote_sticker_with_token(
            owner_user_id,
            token.clone(),
            text,
            sticker_file_id,
            preview_title,
        );
        token
    }

    /// Token lookup with a strict owner check: another user's token never resolves.
    pub fn lookup_quote_sticker_by_token(
        &self,
        owner_user_id: u64,
        token: &str,
    ) -> Option<InlineCachedQuoteSticker> {
        let entry = self.quote_stickers.get(&format!("tok:{token}"))?;
        if entry.owner_user_id != owner_user_id {
            return None;
        }
        Some(entry)
    }

    /// Exact normalized-text lookup (trim + lowercase), owner-scoped by key and value.
    pub fn lookup_quote_sticker_by_text(
        &self,
        owner_user_id: u64,
        text: &str,
    ) -> Option<InlineCachedQuoteSticker> {
        let entry = self
            .quote_stickers
            .get(&format!("txt:{owner_user_id}:{}", text_hash16(text)))?;
        if entry.owner_user_id != owner_user_id {
            return None;
        }
        Some(entry)
    }

    /// Signs a pagination offset for composite keyset cursor `(c1, c2)`; always <= 64 bytes.
    pub fn sign_inline_offset(
        &self,
        user_id: u64,
        mode: &InlineMode,
        c1: i64,
        c2: i64,
        now_unix: i64,
    ) -> String {
        encode_inline_offset(&self.offset_secret, user_id, mode, c1, c2, now_unix)
    }

    /// Verifies an offset against the caller, the current mode and the wall clock.
    pub fn check_inline_offset(
        &self,
        user_id: u64,
        offset: &str,
        mode: &InlineMode,
        now_unix: i64,
    ) -> Option<(i64, i64)> {
        verify_inline_offset(&self.offset_secret, user_id, offset, mode, now_unix)
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 8 random bytes rendered as 16 lowercase hex characters.
fn random_hex16() -> String {
    let mut buf = [0_u8; 8];
    rand::rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

/// Random shuffle seed, always within `1..=u32::MAX`.
fn fresh_anek_seed() -> i64 {
    let mut buf = [0_u8; 4];
    rand::rng().fill_bytes(&mut buf);
    i64::from(u32::from_le_bytes(buf).max(1))
}

/// Packs a seeded keyset cursor into the two offset slots: `c1` is the sort hash,
/// `c2` holds the seed in the high 32 bits and the last id in the low 32 bits.
/// `None` ends the chain when a part does not fit.
fn pack_seeded_cursor(sort_hash: i64, seed: i64, last_id: i64) -> Option<(i64, i64)> {
    let seed = u32::try_from(seed).ok().filter(|seed| *seed > 0)?;
    let last_id = u32::try_from(last_id).ok().filter(|id| *id > 0)?;
    let packed = (u64::from(seed) << 32) | u64::from(last_id);
    Some((sort_hash, packed as i64))
}

/// Reverses `pack_seeded_cursor` into `(sort_hash, seed, last_id)`.
fn unpack_seeded_cursor(c1: i64, c2: i64) -> Option<(i64, i64, i64)> {
    let packed = c2 as u64;
    let seed = i64::from((packed >> 32) as u32);
    let last_id = i64::from(packed as u32);
    ((1..=MAX_ANEK_SEED).contains(&seed) && last_id >= 1).then_some((c1, seed, last_id))
}

/// Stable 16-hex fingerprint of a quote text for the `txt:` cache lane.
fn text_hash16(text: &str) -> String {
    let normalized = text.trim().to_lowercase();
    let digest = Sha256::digest(normalized.as_bytes());
    hex::encode(&digest[..8])
}

/// Constant-time byte comparison, no third-party crates.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

// ---------------------------------------------------------------------------
// Layer 2: pure parser + HMAC offsets
// ---------------------------------------------------------------------------

/// Which quote sticker the user asked for: a staged token or the raw text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuoteStickerSelector {
    Token(String),
    Text(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InlineMode {
    Empty,
    Gif { query: String, terms: Vec<String> },
    Sticker { query: String, terms: Vec<String> },
    Anek { query: String, terms: Vec<String> },
    QuoteHtml { text: String },
    QuoteSticker { selector: QuoteStickerSelector },
    FreeText { raw: String, terms: Vec<String> },
}

impl InlineMode {
    /// Observability label: empty | gif | sticker | anek | quote | quote_sticker | default.
    pub fn otel_label(&self) -> &'static str {
        match self {
            InlineMode::Empty => "empty",
            InlineMode::Gif { .. } => "gif",
            InlineMode::Sticker { .. } => "sticker",
            InlineMode::Anek { .. } => "anek",
            InlineMode::QuoteHtml { .. } => "quote",
            InlineMode::QuoteSticker { .. } => "quote_sticker",
            InlineMode::FreeText { .. } => "default",
        }
    }

    /// One-character mode tag baked into pagination offsets: e|g|s|a|q|t|f.
    pub fn mode_char(&self) -> char {
        match self {
            InlineMode::Empty => 'e',
            InlineMode::Gif { .. } => 'g',
            InlineMode::Sticker { .. } => 's',
            InlineMode::Anek { .. } => 'a',
            InlineMode::QuoteHtml { .. } => 'q',
            InlineMode::QuoteSticker { .. } => 't',
            InlineMode::FreeText { .. } => 'f',
        }
    }

    /// Canonical search text bound into the offset MAC, so a re-typed query
    /// invalidates the previous offset chain.
    pub fn normalized_query(&self) -> String {
        match self {
            InlineMode::Empty => String::new(),
            InlineMode::Gif { terms, .. }
            | InlineMode::Sticker { terms, .. }
            | InlineMode::Anek { terms, .. }
            | InlineMode::FreeText { terms, .. } => terms
                .iter()
                .map(|t| t.to_lowercase())
                .collect::<Vec<_>>()
                .join(" "),
            InlineMode::QuoteHtml { text } => text.trim().to_string(),
            InlineMode::QuoteSticker { selector } => match selector {
                QuoteStickerSelector::Token(token) => format!("token:{token}"),
                QuoteStickerSelector::Text(text) => text.trim().to_string(),
            },
        }
    }
}

/// Splits the raw inline query into words: at most 6 terms, at most 48 chars each.
pub fn tokenize_search_terms(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(str::trim)
        .filter(|term| !term.is_empty())
        .take(MAX_SEARCH_TERMS)
        .map(|term| term.chars().take(MAX_TERM_LEN).collect())
        .collect()
}

fn is_hex_token(value: &str) -> bool {
    value.len() == 16 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn strip_prefix_case_insensitive<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    let mut in_chars = input.char_indices();
    for p in prefix.chars() {
        let (_, ch) = in_chars.next()?;
        let mut ch_lower = ch.to_lowercase();
        if ch_lower.next() != Some(p) || ch_lower.next().is_some() {
            return None;
        }
    }
    let next_idx = in_chars.next().map(|(i, _)| i).unwrap_or(input.len());
    Some(&input[next_idx..])
}

/// Pure command parser. Recognizes: empty query, `gif`/`гиф`, `sticker`/`стикер`,
/// `anek`/`анек`, bare or filled `q`/`ц`, `qst`/`цс` with text or `:token`,
/// and falls back to free text.
pub fn parse_inline_mode(raw: &str) -> InlineMode {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return InlineMode::Empty;
    }

    // Glued `qst:<token>` / `цс:<token>` form (Unicode-safe case-insensitive prefix).
    for prefix in ["qst:", "цс:"] {
        if let Some(after) = strip_prefix_case_insensitive(trimmed, prefix) {
            let rest = after.trim();
            let selector = if is_hex_token(rest) {
                QuoteStickerSelector::Token(rest.to_string())
            } else {
                QuoteStickerSelector::Text(rest.to_string())
            };
            return InlineMode::QuoteSticker { selector };
        }
    }

    let (cmd_word, rest) = match trimmed.split_once(char::is_whitespace) {
        Some((cmd, tail)) => (cmd, tail.trim()),
        None => (trimmed, ""),
    };
    let cmd = cmd_word.to_lowercase();
    match cmd.as_str() {
        "gif" | "гиф" => InlineMode::Gif {
            query: rest.to_string(),
            terms: tokenize_search_terms(rest),
        },
        "sticker" | "стикер" => InlineMode::Sticker {
            query: rest.to_string(),
            terms: tokenize_search_terms(rest),
        },
        "anek" | "анек" => InlineMode::Anek {
            query: rest.to_string(),
            terms: tokenize_search_terms(rest),
        },
        // Bare `q`/`ц` also lands here, with an empty text.
        "q" | "ц" => InlineMode::QuoteHtml {
            text: rest.to_string(),
        },
        "qst" | "цс" => {
            let selector = if is_hex_token(rest) {
                QuoteStickerSelector::Token(rest.to_string())
            } else {
                QuoteStickerSelector::Text(rest.to_string())
            };
            InlineMode::QuoteSticker { selector }
        }
        _ => InlineMode::FreeText {
            raw: trimmed.to_string(),
            terms: tokenize_search_terms(trimmed),
        },
    }
}

/// `v1:{mode_char}:{c1_hex}:{c2_hex}:{exp_hex}:{mac12_hex}`, always <= 64 bytes.
///
/// MAC = sha256(secret || 0x00 || user_id || 0x00 || mode_char || 0x00 ||
/// sha256(norm_query) || 0x00 || c1 || 0x00 || c2 || 0x00 || exp), first 6 bytes in hex.
pub fn encode_inline_offset(
    secret: &[u8; 32],
    user_id: u64,
    mode: &InlineMode,
    c1: i64,
    c2: i64,
    now_unix: i64,
) -> String {
    let exp = (now_unix + INLINE_OFFSET_TTL_SECS).max(0) as u64;
    let mode_char = mode.mode_char();
    let u1 = c1 as u64;
    let u2 = c2 as u64;
    let mac = offset_mac(
        secret,
        user_id,
        mode_char,
        &mode.normalized_query(),
        u1,
        u2,
        exp,
    );
    format!("v1:{mode_char}:{u1:x}:{u2:x}:{exp:x}:{mac}")
}

/// Returns `(c1, c2)` when the offset was signed for this user, this mode and
/// this normalized query, and has not expired. Every foreign or tampered case is `None`.
pub fn verify_inline_offset(
    secret: &[u8; 32],
    user_id: u64,
    offset: &str,
    mode: &InlineMode,
    now_unix: i64,
) -> Option<(i64, i64)> {
    let mut parts = offset.split(':');
    let version = parts.next()?;
    if version != "v1" {
        return None;
    }
    let mode_char_raw = parts.next()?;
    let c1_hex = parts.next()?;
    let c2_hex = parts.next()?;
    let exp_hex = parts.next()?;
    let mac_hex = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if mode_char_raw.chars().count() != 1 {
        return None;
    }
    if mode_char_raw.chars().next()? != mode.mode_char() {
        return None;
    }
    let u1 = u64::from_str_radix(c1_hex, 16).ok()?;
    let u2 = u64::from_str_radix(c2_hex, 16).ok()?;
    let exp = u64::from_str_radix(exp_hex, 16).ok()?;
    if mac_hex.len() != 12 {
        return None;
    }
    if now_unix.max(0) as u64 > exp {
        return None;
    }
    let expected = offset_mac(
        secret,
        user_id,
        mode.mode_char(),
        &mode.normalized_query(),
        u1,
        u2,
        exp,
    );
    if !ct_eq(expected.as_bytes(), mac_hex.as_bytes()) {
        return None;
    }
    Some((u1 as i64, u2 as i64))
}

fn offset_mac(
    secret: &[u8; 32],
    user_id: u64,
    mode_char: char,
    norm_query: &str,
    c1: u64,
    c2: u64,
    exp: u64,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(secret);
    hasher.update([0_u8]);
    hasher.update(user_id.to_be_bytes());
    hasher.update([0_u8]);
    hasher.update([mode_char as u8]);
    hasher.update([0_u8]);
    let query_digest = Sha256::digest(norm_query.as_bytes());
    hasher.update(&query_digest[..]);
    hasher.update([0_u8]);
    hasher.update(c1.to_be_bytes());
    hasher.update([0_u8]);
    hasher.update(c2.to_be_bytes());
    hasher.update([0_u8]);
    hasher.update(exp.to_be_bytes());
    let digest = hasher.finalize();
    hex::encode(&digest[..6])
}

// ---------------------------------------------------------------------------
// Layer 3: readers (database only, never HTTP to anekdot.ru)
// ---------------------------------------------------------------------------

/// One page of approved public media. Caches the `page_size + 1` fetch under
/// `kind|lower_terms|cursor` and reports `has_more` from the extra row.
pub async fn read_public_media_page(
    state: &AppState,
    pool_kind: &str,
    terms: &[String],
    cursor: Option<(i64, i64)>,
    page_size: usize,
) -> AppResult<(Vec<InlinePublicMediaRow>, bool)> {
    let norm_terms = terms
        .iter()
        .map(|t| t.to_lowercase())
        .collect::<Vec<_>>()
        .join(" ");
    let cursor_key = match cursor {
        Some((score, id)) => format!("{score}:{id}"),
        None => "start".to_owned(),
    };
    let key = format!("{pool_kind}|{page_size}|{norm_terms}|{cursor_key}");
    let fetched: Arc<Vec<InlinePublicMediaRow>> =
        match state.inline_state.public_media_cache.get(&key) {
            Some(cached) => cached,
            None => {
                let rows = search_inline_public_media(
                    state.db.pool(),
                    pool_kind,
                    terms,
                    cursor,
                    (page_size + 1) as i64,
                )
                .await?;
                let arc = Arc::new(rows);
                state
                    .inline_state
                    .public_media_cache
                    .insert(key, Arc::clone(&arc));
                arc
            }
        };
    let has_more = fetched.len() > page_size;
    let page = fetched.iter().take(page_size).cloned().collect();
    Ok((page, has_more))
}

/// One page of cached jokes shuffled by `seed`. Database only, the extra row
/// (`page_size + 1`) only powers the `has_more` flag.
pub async fn read_seeded_anek_page(
    state: &AppState,
    seed: i64,
    after: Option<(i64, i64)>,
    page_size: usize,
) -> AppResult<(Vec<SeededAnekRow>, bool)> {
    let mut rows = crate::db::anek::read_inline_aneks_seeded(
        state.db.pool(),
        seed,
        after,
        (page_size + 1) as i64,
    )
    .await?;
    let has_more = rows.len() > page_size;
    rows.truncate(page_size);
    Ok((rows, has_more))
}

/// One keyset page of cached jokes, ordered by descending id. The extra row
/// (`page_size + 1`) only powers the `has_more` flag; there is no HTTP fallback.
pub async fn read_anek_page(
    state: &AppState,
    terms: &[String],
    cursor_id: Option<i64>,
    page_size: usize,
) -> AppResult<(Vec<(i64, String)>, bool)> {
    let rows =
        search_inline_aneks(state.db.pool(), terms, cursor_id, (page_size + 1) as i64).await?;
    let has_more = rows.len() > page_size;
    let page = rows.into_iter().take(page_size).collect();
    Ok((page, has_more))
}

// ---------------------------------------------------------------------------
// Layer 4: handlers and builders
// ---------------------------------------------------------------------------

/// Top-level teloxide endpoint for `Update::filter_inline_query()`.
pub async fn handle_inline_query(
    bot: AppBot,
    q: InlineQuery,
    state: AppState,
) -> ResponseResult<()> {
    state.metrics.record_poll_ok();
    state.metrics.record_update(UpdateKind::InlineQuery);
    state.metrics.record_inline_query();

    let mode = parse_inline_mode(&q.query);
    let span = info_span!(
        "tg.inline_query",
        otel.kind = "server",
        inline.mode = mode.otel_label(),
        inline.results = field::Empty,
        error.kind = field::Empty,
    );
    async {
        if let Err(err) = process_inline_query(&bot, &q, &state, mode).await {
            crate::observability::record_span_error(&err);
            state
                .metrics
                .record_handler_error(HandlerKind::InlineQuery, &err);
            // Never log the raw query: only the error kind.
            warn!(error = %err, "inline query handler failed");
        }
    }
    .instrument(span)
    .await;
    Ok(())
}

async fn process_inline_query(
    bot: &AppBot,
    q: &InlineQuery,
    state: &AppState,
    mode: InlineMode,
) -> AppResult<()> {
    let user_id = inline_owner_id(&q.from);

    // Rate limit first, before any database access. On paginated requests return `[]`
    // so we never mix an Article into a non-empty sticker chain.
    if !state.inline_state.check_rate_limit(user_id) {
        if !q.offset.trim().is_empty() {
            answer_inline(bot, state, q, Vec::new(), None, 0, None).await;
        } else {
            let article = InlineQueryResult::Article(InlineQueryResultArticle::new(
                clamp_result_id(format!("rl_{}", q.id.0)),
                "Слишком много запросов",
                InputMessageContent::Text(
                    InputMessageContentText::new("Подождите несколько секунд и попробуйте снова.")
                        .parse_mode(ParseMode::Html),
                ),
            ));
            answer_inline(bot, state, q, vec![article], None, 0, None).await;
        }
        return Ok(());
    }

    // HMAC offset: forged, stale or mismatched offsets get an empty personal
    // answer without a single database round-trip.
    let cursor = if q.offset.trim().is_empty() {
        None
    } else {
        match state
            .inline_state
            .check_inline_offset(user_id, q.offset.trim(), &mode, now_unix())
        {
            Some(pair) => Some(pair),
            None => {
                answer_inline(bot, state, q, Vec::new(), None, 0, None).await;
                return Ok(());
            }
        }
    };

    match build_inline_answer(state, q, &mode, cursor).await {
        Ok(answer) => {
            tracing::Span::current().record("inline.results", answer.results.len() as i64);
            answer_inline(
                bot,
                state,
                q,
                answer.results,
                answer.next_offset,
                answer.cache_time,
                answer.button,
            )
            .await;
            crate::features::ai_summary::record_feature_event_bg(
                state.db.pool().clone(),
                0,
                "inline_query",
                "inline",
                true,
            );
            Ok(())
        }
        Err(err) => {
            crate::features::ai_summary::record_feature_event_bg(
                state.db.pool().clone(),
                0,
                "inline_query",
                "inline",
                false,
            );
            // Database failure or timeout: span error, handler error metric,
            // non-cacheable fallback; never log q.query.
            crate::observability::record_span_error(&err);
            state
                .metrics
                .record_handler_error(HandlerKind::InlineQuery, &err);
            warn!(error = %err, "inline query data source failed");
            if cursor.is_some() {
                answer_inline(bot, state, q, Vec::new(), None, 0, None).await;
            } else {
                let article = InlineQueryResult::Article(InlineQueryResultArticle::new(
                    clamp_result_id(format!("err_{}", q.id.0)),
                    "Временные сложности",
                    InputMessageContent::Text(
                        InputMessageContentText::new(
                            "Не удалось получить данные. Попробуйте еще раз через минуту.",
                        )
                        .parse_mode(ParseMode::Html),
                    ),
                ));
                answer_inline(bot, state, q, vec![article], None, 0, None).await;
            }
            Ok(())
        }
    }
}

struct InlineAnswer {
    results: Vec<InlineQueryResult>,
    next_offset: Option<String>,
    cache_time: u32,
    button: Option<InlineQueryResultsButton>,
}

async fn build_inline_answer(
    state: &AppState,
    q: &InlineQuery,
    mode: &InlineMode,
    cursor: Option<(i64, i64)>,
) -> AppResult<InlineAnswer> {
    let has_offset = cursor.is_some();
    match mode {
        InlineMode::Empty => build_empty_answer(state, q, cursor).await,
        InlineMode::Gif { terms, .. } => {
            let (rows, has_more) =
                read_public_media_page(state, "gif", terms, cursor, GIF_PAGE_SIZE).await?;
            if rows.is_empty() {
                return Ok(build_empty_state_answer(
                    q,
                    has_offset,
                    "gif_empty",
                    if terms.is_empty() {
                        "В общем inline-каталоге пока нет опубликованных GIF. Владелец бота или админ доверенного чата может добавить их ответом <code>/gif pub [теги]</code>."
                    } else {
                        "Гифок по запросу не нашлось. Попробуйте другие теги или команду <code>gif</code>."
                    },
                ));
            }
            let mut results = Vec::with_capacity(rows.len());
            let mut last_cursor: Option<(i64, i64)> = None;
            for row in &rows {
                results.push(cached_media_result(row));
                last_cursor = Some((row.rank_score, row.id));
            }
            let next_offset = next_page_offset(state, q, mode, last_cursor, has_more);
            Ok(InlineAnswer {
                results,
                next_offset,
                cache_time: GIF_CACHE_TIME,
                button: None,
            })
        }
        InlineMode::Sticker { terms, .. } => {
            let (rows, has_more) =
                read_public_media_page(state, "sticker", terms, cursor, STICKER_PAGE_SIZE).await?;
            if rows.is_empty() {
                return Ok(build_empty_state_answer(
                    q,
                    has_offset,
                    "stk_empty",
                    if terms.is_empty() {
                        "В общем inline-каталоге пока нет опубликованных стикеров. Владелец бота или админ доверенного чата может добавить их ответом <code>/sticker pub [теги]</code>."
                    } else {
                        "Стикеров по запросу не нашлось. Попробуйте другие слова или команду <code>sticker</code>."
                    },
                ));
            }
            // Never mix Articles and CachedStickers in a non-empty sticker page.
            let mut results = Vec::with_capacity(rows.len());
            let mut last_cursor: Option<(i64, i64)> = None;
            for row in &rows {
                results.push(cached_sticker_result(row));
                last_cursor = Some((row.rank_score, row.id));
            }
            let next_offset = next_page_offset(state, q, mode, last_cursor, has_more);
            Ok(InlineAnswer {
                results,
                next_offset,
                cache_time: STICKER_CACHE_TIME,
                button: None,
            })
        }
        InlineMode::Anek { terms, .. } if terms.is_empty() => {
            let (seed, after) = match cursor {
                None => (fresh_anek_seed(), None),
                Some((c1, c2)) => match unpack_seeded_cursor(c1, c2) {
                    Some((sort_hash, seed, last_id)) => (seed, Some((sort_hash, last_id))),
                    None => return Ok(bare_empty_answer()),
                },
            };
            let answer = build_seeded_anek_answer(state, q, mode, seed, after).await?;
            if answer.results.is_empty() {
                let mut empty = build_empty_state_answer(
                    q,
                    has_offset,
                    "anek_empty",
                    "Анекдотов в базе пока нет. Загляните чуть позже.",
                );
                empty.cache_time = 0;
                return Ok(empty);
            }
            Ok(answer)
        }
        InlineMode::Anek { terms, .. } => {
            let (rows, has_more) =
                read_anek_page(state, terms, cursor.map(|(id, _)| id), ANEK_PAGE_SIZE).await?;
            if rows.is_empty() {
                return Ok(build_empty_state_answer(
                    q,
                    has_offset,
                    "anek_empty",
                    "Анекдотов по этому запросу не нашлось. Попробуйте другое слово или <code>anek</code>.",
                ));
            }
            let mut results = Vec::with_capacity(rows.len());
            let mut last_cursor: Option<(i64, i64)> = None;
            for (id, text) in &rows {
                results.push(anek_article(format!("anek_{id}"), text));
                last_cursor = Some((*id, 0));
            }
            let next_offset = next_page_offset(state, q, mode, last_cursor, has_more);
            Ok(InlineAnswer {
                results,
                next_offset,
                cache_time: ANEK_CACHE_TIME,
                button: None,
            })
        }
        InlineMode::QuoteHtml { text } => build_quote_html_answer(state, q, text),
        InlineMode::QuoteSticker { selector } => build_quote_sticker_answer(state, q, selector),
        InlineMode::FreeText { raw, terms } => build_free_text_answer(state, q, raw, terms).await,
    }
}

/// Non-cacheable answer without results, used for rejected seeded cursors.
fn bare_empty_answer() -> InlineAnswer {
    InlineAnswer {
        results: Vec::new(),
        next_offset: None,
        cache_time: 0,
        button: None,
    }
}

/// Signs the keyset cursor of the last row, or ends the chain when there are no
/// more rows or the cursor does not fit into the offset.
fn seeded_next_offset(
    state: &AppState,
    q: &InlineQuery,
    mode: &InlineMode,
    seed: i64,
    rows: &[SeededAnekRow],
    has_more: bool,
) -> Option<String> {
    let cursor = rows
        .last()
        .and_then(|row| pack_seeded_cursor(row.sort_hash, seed, row.id));
    next_page_offset(state, q, mode, cursor, has_more)
}

/// One full page of shuffled jokes, without the help article and GIFs.
async fn build_seeded_anek_answer(
    state: &AppState,
    q: &InlineQuery,
    mode: &InlineMode,
    seed: i64,
    after: Option<(i64, i64)>,
) -> AppResult<InlineAnswer> {
    let (rows, has_more) = read_seeded_anek_page(state, seed, after, ANEK_PAGE_SIZE).await?;
    Ok(InlineAnswer {
        results: rows
            .iter()
            .map(|row| anek_article(format!("anek_{}", row.id), &row.body))
            .collect(),
        next_offset: seeded_next_offset(state, q, mode, seed, &rows, has_more),
        cache_time: 0,
        button: None,
    })
}

/// Empty query. Page 1 holds the command button, the hint article, up to 6 ready
/// gifs and up to 4 shuffled anekdots, and works even when the pools are empty or
/// failing. Later pages continue the same shuffle with anekdots only.
async fn build_empty_answer(
    state: &AppState,
    q: &InlineQuery,
    cursor: Option<(i64, i64)>,
) -> AppResult<InlineAnswer> {
    if let Some((c1, c2)) = cursor {
        let Some((sort_hash, seed, last_id)) = unpack_seeded_cursor(c1, c2) else {
            return Ok(bare_empty_answer());
        };
        let after = Some((sort_hash, last_id));
        return build_seeded_anek_answer(state, q, &InlineMode::Empty, seed, after).await;
    }

    let mut results: Vec<InlineQueryResult> = Vec::new();
    results.push(InlineQueryResult::Article(InlineQueryResultArticle::new(
        "inline_help",
        "Inline-режим Словобота",
        InputMessageContent::Text(
            InputMessageContentText::new(
                "Отправьте <code>gif</code>, <code>sticker</code>, <code>anek</code>, <code>q</code> или <code>qst</code> и допишите текст. Словобот найдет гифки, стикеры и анекдоты, оформит цитату.",
            )
            .parse_mode(ParseMode::Html),
        ),
    )));

    match read_public_media_page(state, "gif", &[], None, EMPTY_GIF_PREVIEW).await {
        Ok((rows, _)) => results.extend(rows.iter().map(cached_media_result)),
        Err(err) => warn!(error = %err, "inline preview: gif pool read failed"),
    }

    let seed = fresh_anek_seed();
    let mut next_offset = None;
    match read_seeded_anek_page(state, seed, None, EMPTY_ANEK_PREVIEW).await {
        Ok((rows, has_more)) => {
            for row in &rows {
                results.push(anek_article(format!("anek_{}", row.id), &row.body));
            }
            next_offset = seeded_next_offset(state, q, &InlineMode::Empty, seed, &rows, has_more);
        }
        Err(err) => warn!(error = %err, "inline preview: anek read failed"),
    }

    let button = Some(InlineQueryResultsButton {
        text: "Команды: gif · sticker · anek · q · qst".to_string(),
        kind: InlineQueryResultsButtonKind::StartParameter("inline_help".into()),
    });
    Ok(InlineAnswer {
        results,
        next_offset,
        cache_time: 0,
        button,
    })
}

/// Empty page 1: a single clear empty-state article. Page > 1: bare `[]`.
fn build_empty_state_answer(
    q: &InlineQuery,
    has_offset: bool,
    id_prefix: &str,
    html_text: &str,
) -> InlineAnswer {
    if has_offset {
        return InlineAnswer {
            results: Vec::new(),
            next_offset: None,
            cache_time: STICKER_EMPTY_CACHE_TIME,
            button: None,
        };
    }
    let article = InlineQueryResult::Article(InlineQueryResultArticle::new(
        clamp_result_id(format!("{id_prefix}_{}", q.id.0)),
        "Ничего не нашлось",
        InputMessageContent::Text(
            InputMessageContentText::new(html_text).parse_mode(ParseMode::Html),
        ),
    ));
    InlineAnswer {
        results: vec![article],
        next_offset: None,
        cache_time: STICKER_EMPTY_CACHE_TIME,
        button: None,
    }
}

/// `q`/`ц`: the author is strictly `q.from` (no substitution), body <= 500 chars,
/// HTML-escaped. With the `quotes` feature the button opens the sticker draft flow.
fn build_quote_html_answer(
    state: &AppState,
    q: &InlineQuery,
    text: &str,
) -> AppResult<InlineAnswer> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        // Bare `q`/`ц` without text: hint instead of an empty quote.
        let article = InlineQueryResult::Article(InlineQueryResultArticle::new(
            format!("q_hint_{}", q.id.0),
            "Цитата",
            InputMessageContent::Text(
                InputMessageContentText::new(
                    "Напишите текст после команды q или ц, и Словобот оформит цитату.",
                )
                .parse_mode(ParseMode::Html),
            ),
        ));
        return Ok(InlineAnswer {
            results: vec![article],
            next_offset: None,
            cache_time: 0,
            button: None,
        });
    }

    let full_name = q.from.full_name();
    let author = escape_html(&full_name);
    let article = styled_quote_article(
        clamp_result_id(format!("q_{}", q.id.0)),
        &author,
        trimmed,
        format!("Отправить цитату от имени {full_name}"),
    );
    let button = if cfg!(feature = "quotes") {
        let token = state
            .inline_state
            .stage_quote_draft(inline_owner_id(&q.from), trimmed.to_string());
        Some(InlineQueryResultsButton {
            text: "Стикер из этой цитаты".to_string(),
            kind: InlineQueryResultsButtonKind::StartParameter(format!("qinline_{token}")),
        })
    } else {
        None
    };
    Ok(InlineAnswer {
        results: vec![article],
        next_offset: None,
        cache_time: 0,
        button,
    })
}

/// `qst`/`цс`: a sticker is rendered only on an exact owner-scoped cache hit
/// (never while the user is typing). On a miss: HTML fallback plus the draft button.
fn build_quote_sticker_answer(
    state: &AppState,
    q: &InlineQuery,
    selector: &QuoteStickerSelector,
) -> AppResult<InlineAnswer> {
    let owner = inline_owner_id(&q.from);
    let hit = match selector {
        QuoteStickerSelector::Token(token) => state
            .inline_state
            .lookup_quote_sticker_by_token(owner, token),
        QuoteStickerSelector::Text(text) => {
            state.inline_state.lookup_quote_sticker_by_text(owner, text)
        }
    };

    if let Some(sticker) = hit {
        let result = InlineQueryResultCachedSticker::new(
            clamp_result_id(format!("qst_{}", sticker.token)),
            FileId(sticker.sticker_file_id.clone()),
        );
        return Ok(InlineAnswer {
            results: vec![InlineQueryResult::CachedSticker(result)],
            next_offset: None,
            cache_time: 0,
            button: None,
        });
    }

    let fallback_text = match selector {
        QuoteStickerSelector::Text(text) if !text.trim().is_empty() => Some(text.trim()),
        _ => None,
    };
    let (article, button) = if let Some(text) = fallback_text {
        let button = if cfg!(feature = "quotes") {
            let token = state
                .inline_state
                .stage_quote_draft(owner, text.to_string());
            Some(InlineQueryResultsButton {
                text: "Стикер из этой цитаты".to_string(),
                kind: InlineQueryResultsButtonKind::StartParameter(format!("qinline_{token}")),
            })
        } else {
            None
        };
        let article = styled_quote_article(
            clamp_result_id(format!("qst_fb_{}", q.id.0)),
            &escape_html(&q.from.full_name()),
            text,
            "Оформить текст как цитату".to_string(),
        );
        (article, button)
    } else {
        let article = InlineQueryResult::Article(InlineQueryResultArticle::new(
            clamp_result_id(format!("qst_miss_{}", q.id.0)),
            "Стикер не найден",
            InputMessageContent::Text(
                InputMessageContentText::new(
                    "Стикер не найден или устарел. Отправьте <code>qst</code> и текст цитаты заново.",
                )
                .parse_mode(ParseMode::Html),
            ),
        ));
        (article, None)
    };
    Ok(InlineAnswer {
        results: vec![article],
        next_offset: None,
        cache_time: 0,
        button,
    })
}

/// Free text: HTML quote from `q.from` plus up to 6 anekdot matches.
async fn build_free_text_answer(
    state: &AppState,
    q: &InlineQuery,
    raw: &str,
    terms: &[String],
) -> AppResult<InlineAnswer> {
    let mut results = vec![styled_quote_article(
        clamp_result_id(format!("ft_{}", q.id.0)),
        &escape_html(&q.from.full_name()),
        raw.trim(),
        "Отправить как оформленную цитату".to_string(),
    )];
    match read_anek_page(state, terms, None, FREE_TEXT_ANEK_LIMIT).await {
        Ok((anek_rows, _)) => {
            for (id, text) in &anek_rows {
                results.push(anek_article(format!("anek_{id}"), text));
            }
        }
        Err(err) => warn!(
            error_kind = err.kind_str(),
            "inline free-text: anek read failed"
        ),
    }
    Ok(InlineAnswer {
        results,
        next_offset: None,
        cache_time: 0,
        button: None,
    })
}

fn cached_media_result(row: &InlinePublicMediaRow) -> InlineQueryResult {
    let id = clamp_result_id(format!("gif_{}", row.id));
    let title = non_empty_tag(row.inline_tags.as_deref());
    match row.media_format.as_deref() {
        Some("mpeg4_gif") => {
            let mut gif = InlineQueryResultCachedMpeg4Gif::new(id, FileId(row.file_id.clone()));
            if let Some(title) = title {
                gif = gif.title(title);
            }
            InlineQueryResult::CachedMpeg4Gif(gif)
        }
        // `gif` and `None` both render as plain GIF.
        _ => {
            let mut gif = InlineQueryResultCachedGif::new(id, FileId(row.file_id.clone()));
            if let Some(title) = title {
                gif = gif.title(title);
            }
            InlineQueryResult::CachedGif(gif)
        }
    }
}

fn cached_sticker_result(row: &InlinePublicMediaRow) -> InlineQueryResult {
    InlineQueryResult::CachedSticker(InlineQueryResultCachedSticker::new(
        clamp_result_id(format!("stk_{}", row.id)),
        FileId(row.file_id.clone()),
    ))
}

fn anek_article(id: String, text: &str) -> InlineQueryResult {
    let trimmed = text.trim();
    let body: String = trimmed.chars().take(MAX_ANEK_BODY_CHARS).collect();
    let title: String = body
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(MAX_ANEK_TITLE_CHARS)
        .collect();
    let description: String = body.chars().take(MAX_ANEK_DESC_CHARS).collect();
    InlineQueryResult::Article(
        InlineQueryResultArticle::new(
            id,
            format!("😂 {title}"),
            InputMessageContent::Text(
                InputMessageContentText::new(escape_html(&body)).parse_mode(ParseMode::Html),
            ),
        )
        .description(description),
    )
}

fn styled_quote_article(
    id: String,
    author: &str,
    body: &str,
    description: String,
) -> InlineQueryResult {
    let body_limited: String = body.trim().chars().take(MAX_QUOTE_BODY_CHARS).collect();
    let title: String = body_limited.chars().take(MAX_QUOTE_TITLE_CHARS).collect();
    let html = format!(
        "<blockquote>«{body}»</blockquote>\n<i>© {author}</i>",
        body = escape_html(&body_limited),
    );
    InlineQueryResult::Article(
        InlineQueryResultArticle::new(
            id,
            format!("💬 {title}"),
            InputMessageContent::Text(
                InputMessageContentText::new(html).parse_mode(ParseMode::Html),
            ),
        )
        .description(description),
    )
}

fn next_page_offset(
    state: &AppState,
    q: &InlineQuery,
    mode: &InlineMode,
    last_cursor: Option<(i64, i64)>,
    has_more: bool,
) -> Option<String> {
    if !has_more {
        return None;
    }
    let (c1, c2) = last_cursor?;
    Some(
        state
            .inline_state
            .sign_inline_offset(inline_owner_id(&q.from), mode, c1, c2, now_unix()),
    )
}

fn clamp_result_id(id: String) -> String {
    if id.len() <= MAX_RESULT_ID_LEN {
        return id;
    }
    let digest = Sha256::digest(id.as_bytes());
    hex::encode(&digest[..16])
}

fn inline_owner_id(user: &User) -> u64 {
    user.id.0
}

fn non_empty_tag(tag: Option<&str>) -> Option<String> {
    tag.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Sends the answer with the shared invariants: <= 50 results, <= 64-byte ids and
/// offsets, `is_personal(true)`. Stale `QUERY_ID_INVALID`/`query is too old` errors
/// are ignored quietly; everything else (429/RetryAfter included) goes to metrics
/// without retries and without panics.
async fn answer_inline(
    bot: &AppBot,
    state: &AppState,
    q: &InlineQuery,
    results: Vec<InlineQueryResult>,
    next_offset: Option<String>,
    cache_time: u32,
    button: Option<InlineQueryResultsButton>,
) {
    let mut results = results;
    results.truncate(MAX_INLINE_RESULTS);

    let mut request = bot
        .answer_inline_query(q.id.clone(), results)
        .cache_time(cache_time)
        .is_personal(true);
    if let Some(offset) = next_offset.filter(|offset| offset.len() <= MAX_OFFSET_LEN) {
        request = request.next_offset(offset);
    }
    if let Some(button) = button {
        request = request.button(button);
    }

    match request.await {
        Ok(_) => {}
        Err(err) => {
            if is_stale_inline_query_error(&err) {
                // The user switched away or the query aged out: nothing to do,
                // and no noise in handler_errors.
            } else {
                state.metrics.record_telegram_error(&err);
                let mode_label = parse_inline_mode(&q.query).otel_label();
                warn!(
                    mode = mode_label,
                    error = %err,
                    "answerInlineQuery failed"
                );
            }
        }
    }
}

fn is_stale_inline_query_error(err: &teloxide::RequestError) -> bool {
    let text = err.to_string().to_ascii_lowercase();
    text.contains("query_id_invalid") || text.contains("query is too old")
}

/// Bot API 10.x guest mode: `answerGuestQuery` stays a separate reply channel, but
/// the content sources are the same public readers as inline mode
/// (`read_public_media_page` for gif/sticker, `read_anek_page` for anek). This
/// closes the old `GIF_POOL_SCOPE=global` leak: guests only ever see the public
/// media pool. Unknown non-guest updates are ignored quietly.
pub async fn handle_guest_or_unknown_update(
    bot: AppBot,
    update: Update,
    state: AppState,
) -> ResponseResult<()> {
    let Some(gm) = tg_raw::extract_guest_message(&update) else {
        return Ok(());
    };
    state.metrics.record_poll_ok();
    state.metrics.record_guest_query();

    let bot_tag = format!("@{}", state.bot_username.to_lowercase());
    let cleaned: String = gm
        .query_text()
        .split_whitespace()
        .filter(|tok| tok.to_lowercase() != bot_tag)
        .collect::<Vec<_>>()
        .join(" ");
    let mode = parse_inline_mode(&cleaned);
    let author: Option<String> = gm
        .from
        .as_ref()
        .map(|u| escape_html(&u.full_name()).into_owned());
    let guest_owner: u64 = gm.from.as_ref().map(inline_owner_id).unwrap_or(0);
    let guest_ref = gm.guest_query_id.to_string();
    if guest_owner > 0 && !state.inline_state.check_rate_limit(guest_owner) {
        return Ok(());
    }

    let mut results: Vec<InlineQueryResult> = Vec::new();
    build_guest_results(
        &state,
        author.as_deref(),
        guest_owner,
        &guest_ref,
        &mode,
        &mut results,
    )
    .await;

    let first = results
        .into_iter()
        .next()
        .unwrap_or_else(|| guest_fallback_article(&guest_ref));
    if let Err(err) = bot
        .answer_guest_query(gm.guest_query_id, first)
        .timeout(Duration::from_secs(5))
        .await
    {
        warn!(error = %err.request_error, "answerGuestQuery failed");
    }
    Ok(())
}

async fn build_guest_results(
    state: &AppState,
    author: Option<&str>,
    guest_owner: u64,
    guest_ref: &str,
    mode: &InlineMode,
    results: &mut Vec<InlineQueryResult>,
) {
    match mode {
        InlineMode::Empty => {
            push_guest_media(state, "gif", &[], results).await;
            if results.is_empty() {
                push_guest_anek(state, &[], results).await;
            }
        }
        InlineMode::Gif { terms, .. } => push_guest_media(state, "gif", terms, results).await,
        InlineMode::Sticker { terms, .. } => {
            push_guest_media(state, "sticker", terms, results).await
        }
        InlineMode::Anek { terms, .. } => push_guest_anek(state, terms, results).await,
        InlineMode::QuoteHtml { text } => {
            if let Some(article) = guest_quote_article(author, text, guest_ref) {
                results.push(article);
            }
        }
        InlineMode::QuoteSticker { selector } => {
            let hit = match selector {
                QuoteStickerSelector::Token(token) => state
                    .inline_state
                    .lookup_quote_sticker_by_token(guest_owner, token),
                QuoteStickerSelector::Text(text) => state
                    .inline_state
                    .lookup_quote_sticker_by_text(guest_owner, text),
            };
            if let Some(sticker) = hit {
                let result = InlineQueryResultCachedSticker::new(
                    clamp_result_id(format!("qst_{}", sticker.token)),
                    FileId(sticker.sticker_file_id.clone()),
                );
                results.push(InlineQueryResult::CachedSticker(result));
            } else if let Some(text) = selector_text(selector)
                && let Some(article) = guest_quote_article(author, text, guest_ref)
            {
                results.push(article);
            }
        }
        InlineMode::FreeText { raw, terms } => {
            if let Some(article) = guest_quote_article(author, raw, guest_ref) {
                results.push(article);
            } else {
                push_guest_anek(state, terms, results).await;
            }
        }
    }
}

async fn push_guest_media(
    state: &AppState,
    pool_kind: &str,
    terms: &[String],
    results: &mut Vec<InlineQueryResult>,
) {
    match read_public_media_page(state, pool_kind, terms, None, 1).await {
        Ok((rows, _)) => {
            for row in rows.iter() {
                results.push(if pool_kind == "sticker" {
                    cached_sticker_result(row)
                } else {
                    cached_media_result(row)
                });
            }
        }
        Err(err) => warn!(error = %err, "guest query: media pool read failed"),
    }
}

async fn push_guest_anek(state: &AppState, terms: &[String], results: &mut Vec<InlineQueryResult>) {
    let page = if terms.is_empty() {
        read_seeded_anek_page(state, fresh_anek_seed(), None, 1)
            .await
            .map(|(rows, _)| {
                rows.into_iter()
                    .map(|row| (row.id, row.body))
                    .collect::<Vec<_>>()
            })
    } else {
        read_anek_page(state, terms, None, 1)
            .await
            .map(|(rows, _)| rows)
    };
    match page {
        Ok(rows) => {
            for (id, text) in &rows {
                results.push(anek_article(format!("ganek_{id}"), text));
            }
        }
        Err(err) => warn!(error = %err, "guest query: anek read failed"),
    }
}

fn guest_quote_article(
    author: Option<&str>,
    body: &str,
    guest_ref: &str,
) -> Option<InlineQueryResult> {
    if body.trim().is_empty() {
        return None;
    }
    Some(styled_quote_article(
        clamp_result_id(format!("gq_{guest_ref}")),
        author.unwrap_or("Гость"),
        body,
        "Отправить цитату".to_string(),
    ))
}

fn guest_fallback_article(guest_ref: &str) -> InlineQueryResult {
    InlineQueryResult::Article(InlineQueryResultArticle::new(
        clamp_result_id(format!("gq_empty_{guest_ref}")),
        "Ничего не нашлось",
        InputMessageContent::Text(
            InputMessageContentText::new(
                "Ничего не нашлось. Попробуйте <code>anek</code>, <code>gif</code> или <code>q текст</code>.",
            )
            .parse_mode(ParseMode::Html),
        ),
    ))
}

fn selector_text(selector: &QuoteStickerSelector) -> Option<&str> {
    match selector {
        QuoteStickerSelector::Text(text) => Some(text),
        QuoteStickerSelector::Token(_) => None,
    }
}

/// Chosen inline results: metrics and span only. `ChosenInlineResult` carries the
/// raw query text, so it is never logged and never echoed anywhere.
pub async fn handle_chosen_inline_result(
    _bot: AppBot,
    _chosen: ChosenInlineResult,
    state: AppState,
) -> ResponseResult<()> {
    state.metrics.record_poll_ok();
    state.metrics.record_inline_chosen();
    crate::features::ai_summary::record_feature_event_bg(
        state.db.pool().clone(),
        0,
        "inline_chosen",
        "inline",
        true,
    );
    let span = info_span!(
        "tg.update",
        otel.kind = "server",
        telegram.update_kind = "chosen_inline_result",
    );
    async {}.instrument(span).await;
    Ok(())
}

/// Inline-mode callback buttons handled purely through `inline_message_id`
/// (never `regular_message()`). No active inline results attach `inl:` keyboards yet,
/// so every inline callback is safely acknowledged without modifying any message
/// until signed action payloads are introduced in a follow-up stage.
pub async fn handle_inline_callback_query(
    bot: &AppBot,
    _state: &AppState,
    q: &CallbackQuery,
) -> AppResult<()> {
    let _ = bot.answer_callback_query(q.id.clone()).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn test_state() -> InlineRuntimeState {
        InlineRuntimeState::new("123456:TEST-TOKEN")
    }

    #[test]
    fn parses_empty_query() {
        assert!(matches!(parse_inline_mode(""), InlineMode::Empty));
        assert!(matches!(parse_inline_mode("   "), InlineMode::Empty));
        assert!(matches!(parse_inline_mode("\n\t "), InlineMode::Empty));
    }

    #[test]
    fn parses_gif_commands() {
        assert!(matches!(parse_inline_mode("gif"), InlineMode::Gif { .. }));
        assert!(matches!(
            parse_inline_mode("gif cats"),
            InlineMode::Gif { terms, .. } if terms == ["cats"]
        ));
        assert!(matches!(parse_inline_mode("гиф"), InlineMode::Gif { .. }));
        assert!(matches!(
            parse_inline_mode("ГИФ dogs"),
            InlineMode::Gif { terms, .. } if terms == ["dogs"]
        ));
    }

    #[test]
    fn parses_sticker_commands() {
        assert!(matches!(
            parse_inline_mode("sticker"),
            InlineMode::Sticker { .. }
        ));
        assert!(matches!(
            parse_inline_mode("стикер кот"),
            InlineMode::Sticker { terms, .. } if terms == ["кот"]
        ));
    }

    #[test]
    fn parses_anek_commands() {
        assert!(matches!(parse_inline_mode("anek"), InlineMode::Anek { .. }));
        assert!(matches!(
            parse_inline_mode("анек про программистов"),
            InlineMode::Anek { terms, .. } if terms == ["про", "программистов"]
        ));
    }

    #[test]
    fn parses_quote_commands() {
        assert!(matches!(
            parse_inline_mode("q hello"),
            InlineMode::QuoteHtml { text } if text == "hello"
        ));
        assert!(matches!(
            parse_inline_mode("ц привет"),
            InlineMode::QuoteHtml { text } if text == "привет"
        ));
        // Bare `q`/`ц` without text still parse as QuoteHtml with an empty body.
        assert!(matches!(
            parse_inline_mode("q"),
            InlineMode::QuoteHtml { text } if text.is_empty()
        ));
        assert!(matches!(
            parse_inline_mode("ц"),
            InlineMode::QuoteHtml { text } if text.is_empty()
        ));
    }

    #[test]
    fn parses_quote_sticker_commands() {
        let token = "0123456789abcdef";
        assert!(matches!(
            parse_inline_mode(&format!("qst {token}")),
            InlineMode::QuoteSticker {
                selector: QuoteStickerSelector::Token(ref t),
            } if t == token
        ));
        assert!(matches!(
            parse_inline_mode(&format!("qst:{token}")),
            InlineMode::QuoteSticker {
                selector: QuoteStickerSelector::Token(ref t),
            } if t == token
        ));
        assert!(matches!(
            parse_inline_mode("цс Some text"),
            InlineMode::QuoteSticker {
                selector: QuoteStickerSelector::Text(ref t),
            } if t == "Some text"
        ));
        assert!(matches!(
            parse_inline_mode("qst hello"),
            InlineMode::QuoteSticker {
                selector: QuoteStickerSelector::Text(ref t),
            } if t == "hello"
        ));
    }

    #[test]
    fn parses_free_text_and_falls_through() {
        match parse_inline_mode("привет как дела") {
            InlineMode::FreeText { raw, terms } => {
                assert_eq!(raw, "привет как дела");
                assert_eq!(terms, vec!["привет", "как", "дела"]);
            }
            other => panic!("unexpected mode: {other:?}"),
        }
        // An unknown command stays free text.
        assert!(matches!(
            parse_inline_mode("quote me"),
            InlineMode::FreeText { .. }
        ));
    }

    #[test]
    fn tokenizes_with_limits() {
        let many: Vec<String> = (1..=10).map(|i| format!("term{i}")).collect();
        assert_eq!(
            tokenize_search_terms(&many.join(" ")).len(),
            MAX_SEARCH_TERMS
        );
        let long_word: String = "a".repeat(100);
        let terms = tokenize_search_terms(&long_word);
        assert_eq!(terms.len(), 1);
        assert_eq!(terms[0].chars().count(), MAX_TERM_LEN);
        assert!(
            tokenize_search_terms("  spaced   words  ")
                .into_iter()
                .all(|t| t == t.trim())
        );
    }

    #[test]
    fn handles_emoji_cyrillic_and_multi_word_queries() {
        match parse_inline_mode("anek 😂 привет мир") {
            InlineMode::Anek { terms, .. } => {
                assert_eq!(terms, vec!["😂", "привет", "мир"]);
            }
            other => panic!("unexpected mode: {other:?}"),
        }
        let long_body = "ы".repeat(2000);
        match parse_inline_mode(&format!("q {long_body}")) {
            InlineMode::QuoteHtml { text } => assert_eq!(text.chars().count(), 2000),
            other => panic!("unexpected mode: {other:?}"),
        }
    }

    #[test]
    fn result_ids_and_offsets_fit_64_bytes() {
        assert!(format!("gif_{}", i64::MAX).len() <= MAX_RESULT_ID_LEN);
        assert!(format!("stk_{}", i64::MIN).len() <= MAX_RESULT_ID_LEN);
        assert!(format!("anek_{}", i64::MIN).len() <= MAX_RESULT_ID_LEN);
        assert!(format!("q_{}", i64::MAX).len() <= MAX_RESULT_ID_LEN);
        assert!(format!("qst_{}", "0123456789abcdef").len() <= MAX_RESULT_ID_LEN);

        let state = test_state();
        let mode = parse_inline_mode(&format!("gif {}", "x".repeat(MAX_TERM_LEN)));
        let offset = state.sign_inline_offset(u64::MAX, &mode, i64::MIN, i64::MAX, now_unix());
        assert!(offset.len() <= MAX_OFFSET_LEN, "offset too long: {offset}");
        assert!(matches!(
            parse_inline_mode("ЦС:0123456789abcdef"),
            InlineMode::QuoteSticker {
                selector: QuoteStickerSelector::Token(ref t)
            } if t == "0123456789abcdef"
        ));
        assert!(matches!(
            parse_inline_mode("QST:0123456789abcdef"),
            InlineMode::QuoteSticker {
                selector: QuoteStickerSelector::Token(ref t)
            } if t == "0123456789abcdef"
        ));
    }

    #[test]
    fn hmac_offset_roundtrip() {
        let state = test_state();
        let mode = parse_inline_mode("gif cats");
        let offset = state.sign_inline_offset(42, &mode, 7, 2, now_unix());
        let (c1, c2) = state
            .check_inline_offset(42, &offset, &mode, now_unix())
            .expect("valid offset");
        assert_eq!((c1, c2), (7, 2));
    }

    #[test]
    fn hmac_offset_rejects_foreign_user() {
        let state = test_state();
        let mode = parse_inline_mode("gif cats");
        let offset = state.sign_inline_offset(42, &mode, 7, 2, now_unix());
        assert!(
            state
                .check_inline_offset(43, &offset, &mode, now_unix())
                .is_none()
        );
    }

    #[test]
    fn hmac_offset_rejects_other_query_and_mode() {
        let state = test_state();
        let mode = parse_inline_mode("gif cats");
        let offset = state.sign_inline_offset(42, &mode, 7, 2, now_unix());
        // Same mode char, different normalized query.
        let other_query = parse_inline_mode("gif dogs");
        assert!(
            state
                .check_inline_offset(42, &offset, &other_query, now_unix())
                .is_none()
        );
        // Different mode char.
        let other_mode = parse_inline_mode("anek cats");
        assert!(
            state
                .check_inline_offset(42, &offset, &other_mode, now_unix())
                .is_none()
        );
    }

    #[test]
    fn hmac_offset_rejects_tamper_and_garbage() {
        let state = test_state();
        let mode = parse_inline_mode("gif cats");
        let offset = state.sign_inline_offset(42, &mode, 7, 2, now_unix());

        // Flip the last MAC character.
        let mut bytes = offset.as_bytes().to_vec();
        let last = bytes.len() - 1;
        bytes[last] = if bytes[last] == b'a' { b'b' } else { b'a' };
        let tampered = String::from_utf8(bytes).expect("ascii");
        assert!(
            state
                .check_inline_offset(42, &tampered, &mode, now_unix())
                .is_none()
        );

        assert!(
            state
                .check_inline_offset(42, "v2:g:0000000000000007", &mode, now_unix())
                .is_none()
        );
        assert!(
            state
                .check_inline_offset(42, "garbage", &mode, now_unix())
                .is_none()
        );
        assert!(
            state
                .check_inline_offset(42, "", &mode, now_unix())
                .is_none()
        );
    }

    #[test]
    fn hmac_offset_rejects_expiry() {
        let state = test_state();
        let mode = parse_inline_mode("gif cats");
        // Signed 700s ago: expiry (600s TTL) is already 100s in the past.
        let offset = state.sign_inline_offset(42, &mode, 7, 2, now_unix() - 700);
        assert!(
            state
                .check_inline_offset(42, &offset, &mode, now_unix())
                .is_none()
        );
    }

    #[test]
    fn rate_limiter_is_per_user() {
        let state = test_state();
        let now = Instant::now();
        for i in 0..INLINE_RATE_LIMIT {
            assert!(
                state.check_rate_limit_with_cap(7, INLINE_RATE_LIMIT, INLINE_RATE_WINDOW, now),
                "request {i} must pass"
            );
        }
        assert!(!state.check_rate_limit_with_cap(7, INLINE_RATE_LIMIT, INLINE_RATE_WINDOW, now));
        // A different user has a fresh budget.
        assert!(state.check_rate_limit_with_cap(8, INLINE_RATE_LIMIT, INLINE_RATE_WINDOW, now));
        // After the window passes, the counter resets.
        let later = now + Duration::from_secs(INLINE_RATE_WINDOW_SECS + 1);
        assert!(state.check_rate_limit_with_cap(7, INLINE_RATE_LIMIT, INLINE_RATE_WINDOW, later));
    }

    #[test]
    fn quote_drafts_are_single_use_and_owner_scoped() {
        let state = test_state();
        let token = state.stage_quote_draft(100, "текст цитаты".to_string());
        assert_eq!(token.len(), 16);
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));

        assert_eq!(
            state.take_quote_draft(&token, 100).as_deref(),
            Some("текст цитаты")
        );
        // Taken once: a second take returns nothing.
        assert_eq!(state.take_quote_draft(&token, 100), None);

        // Foreign caller never sees the draft, the owner still can.
        let token2 = state.stage_quote_draft(200, "другая".to_string());
        let probe = token2.clone();
        assert_eq!(state.take_quote_draft(&probe, 300), None);
        assert_eq!(
            state.take_quote_draft(&token2, 200).as_deref(),
            Some("другая")
        );

        // Per-owner cap evicts oldest draft cleanly (F3).
        let first = state.stage_quote_draft(555, "draft_0".to_string());
        for i in 1..=MAX_DRAFTS_PER_USER {
            state.stage_quote_draft(555, format!("draft_{i}"));
        }
        assert_eq!(state.take_quote_draft(&first, 555), None);
        assert_eq!(
            crate::db::media_pool::sanitize_inline_tags(Some("кот\nмем\tтоп")),
            Some("кот мем топ".to_string())
        );
    }

    #[test]
    fn quote_draft_expires_after_ttl() {
        let state = test_state();
        let token = state.stage_quote_draft(100, "текст".to_string());
        let stale = InlineQuoteDraft {
            owner_user_id: 100,
            text: "текст".to_string(),
            created_at_unix: now_unix() - QUOTE_DRAFT_TTL_SECS - 1,
        };
        state.quote_drafts.insert(token.clone(), stale);
        assert_eq!(state.take_quote_draft(&token, 100), None);
    }

    #[test]
    fn quote_stickers_are_owner_scoped() {
        let state = test_state();
        let token =
            state.store_quote_sticker(100, "цитата", "FILE_ID".to_string(), "Превью".to_string());
        assert_eq!(token.len(), 16);

        let by_token = state
            .lookup_quote_sticker_by_token(100, &token)
            .expect("owner lookup");
        assert_eq!(by_token.owner_user_id, 100);
        assert_eq!(by_token.sticker_file_id, "FILE_ID");

        // Foreign owner: same token, different user: nothing.
        assert!(state.lookup_quote_sticker_by_token(200, &token).is_none());

        // Text lane normalizes trim/case and is owner-scoped by key.
        assert!(
            state
                .lookup_quote_sticker_by_text(100, "  Цитата  ")
                .is_some()
        );
        assert!(state.lookup_quote_sticker_by_text(200, "цитата").is_none());
        assert!(
            state
                .lookup_quote_sticker_by_text(100, "другой текст")
                .is_none()
        );
    }

    #[test]
    fn fresh_anek_seed_stays_in_range() {
        for _ in 0..1_000 {
            let seed = fresh_anek_seed();
            assert!((1..=MAX_ANEK_SEED).contains(&seed), "bad seed {seed}");
        }
    }

    #[test]
    fn seeded_cursor_rejects_out_of_range_parts() {
        let max_id = i64::from(u32::MAX);
        for (seed, last_id) in [
            (0, 1),
            (-1, 1),
            (MAX_ANEK_SEED + 1, 1),
            (1, 0),
            (1, -1),
            (1, max_id + 1),
        ] {
            assert_eq!(
                pack_seeded_cursor(0, seed, last_id),
                None,
                "{seed} {last_id}"
            );
        }
        // Both parts are zero, only the seed is zero, only the id is zero.
        for c2 in [0, 1, 1_i64 << 32] {
            assert_eq!(unpack_seeded_cursor(0, c2), None, "{c2}");
        }
    }

    #[test]
    fn seeded_cursor_survives_packing_and_offset_signing() {
        let state = test_state();
        let now = now_unix();
        for mode in [InlineMode::Empty, parse_inline_mode("anek")] {
            for sort_hash in [i64::MIN, -1, 0, i64::MAX] {
                for seed in [1, MAX_ANEK_SEED] {
                    for last_id in [1, i64::from(u32::MAX)] {
                        let (c1, c2) =
                            pack_seeded_cursor(sort_hash, seed, last_id).expect("valid cursor");
                        let offset = state.sign_inline_offset(u64::MAX, &mode, c1, c2, now);
                        assert!(offset.len() <= MAX_OFFSET_LEN, "offset too long: {offset}");
                        let (c1, c2) = state
                            .check_inline_offset(u64::MAX, &offset, &mode, now)
                            .expect("valid offset");
                        assert_eq!(
                            unpack_seeded_cursor(c1, c2),
                            Some((sort_hash, seed, last_id))
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn mode_labels_and_chars_are_stable() {
        let cases = [
            (InlineMode::Empty, "empty", 'e'),
            (parse_inline_mode("gif"), "gif", 'g'),
            (parse_inline_mode("sticker"), "sticker", 's'),
            (parse_inline_mode("anek"), "anek", 'a'),
            (parse_inline_mode("q text"), "quote", 'q'),
            (parse_inline_mode("qst text"), "quote_sticker", 't'),
            (parse_inline_mode("hello"), "default", 'f'),
        ];
        for (mode, label, mode_char) in cases {
            assert_eq!(mode.otel_label(), label);
            assert_eq!(mode.mode_char(), mode_char);
        }
    }
}
