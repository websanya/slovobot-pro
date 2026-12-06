-- slovobot-pro PostgreSQL 17 schema
-- Indefinite message history, Slovobot analytics/reputation/toxic/nofuck/media/jokes,
-- and QuotLy settings/stickerpacks/cache.

-- 1. Chats, Users, Memberships
CREATE TABLE chats (
    chat_id                 BIGINT PRIMARY KEY,
    chat_type               TEXT NOT NULL,                 -- 'private' | 'group' | 'supergroup'
    title                   TEXT,
    username                TEXT,
    is_forum                BOOLEAN NOT NULL DEFAULT FALSE,
    rating_enabled          BOOLEAN NOT NULL DEFAULT TRUE, -- /rating_switch
    gif_enabled             BOOLEAN NOT NULL DEFAULT TRUE, -- /gif_off
    custom_rep_triggers     BOOLEAN NOT NULL DEFAULT FALSE,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE users (
    user_id               BIGINT PRIMARY KEY,
    username              TEXT,
    first_name            TEXT NOT NULL,
    last_name             TEXT,
    is_bot                BOOLEAN NOT NULL DEFAULT FALSE,
    avatar_file_unique_id TEXT,
    avatar_checked_at     TIMESTAMPTZ,
    updated_at            TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_users_username ON users (LOWER(username)) WHERE username IS NOT NULL;

CREATE TABLE chat_members (
    chat_id          BIGINT NOT NULL REFERENCES chats(chat_id) ON DELETE CASCADE,
    user_id          BIGINT NOT NULL REFERENCES users(user_id) ON DELETE CASCADE,
    is_tg_admin      BOOLEAN NOT NULL DEFAULT FALSE,
    tg_admin_title   TEXT,
    admin_checked_at TIMESTAMPTZ,
    rating_muted     BOOLEAN NOT NULL DEFAULT FALSE, -- /rating_mute
    last_seen_at     TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (chat_id, user_id)
);

-- 2. Indefinite Full Message Archive
CREATE TABLE messages (
    id                  BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    chat_id             BIGINT NOT NULL,
    message_id          INTEGER NOT NULL,
    message_thread_id   INTEGER,
    user_id             BIGINT,
    sender_chat_id      BIGINT,
    sender_name_cache   TEXT,
    reply_to_message_id INTEGER,
    forward_origin      JSONB,
    text                TEXT,
    entities            JSONB,
    media_type          TEXT NOT NULL DEFAULT 'text', -- 'text'|'photo'|'video'|'animation'|'sticker'|'voice'|'video_note'|'document'|'audio'
    file_id             TEXT,
    file_unique_id      TEXT,
    is_topic_message    BOOLEAN NOT NULL DEFAULT FALSE,
    created_at          TIMESTAMPTZ NOT NULL,
    UNIQUE (chat_id, message_id)
);

CREATE INDEX idx_messages_chat_created
    ON messages (chat_id, created_at DESC)
    INCLUDE (message_id, reply_to_message_id, message_thread_id, user_id);
CREATE INDEX idx_messages_chat_msgid
    ON messages (chat_id, message_id DESC);
CREATE INDEX idx_messages_chat_reply
    ON messages (chat_id, reply_to_message_id)
    WHERE reply_to_message_id IS NOT NULL;
CREATE INDEX idx_messages_file_unique
    ON messages (file_unique_id)
    WHERE file_unique_id IS NOT NULL;

-- 3. Tokenized Word Frequencies + Zero-Full-Scan Materialized Rollups
CREATE TABLE word_stats (
    chat_id      BIGINT NOT NULL,
    user_id      BIGINT NOT NULL,
    word         TEXT NOT NULL,
    cnt          BIGINT NOT NULL DEFAULT 0,
    last_used_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (chat_id, user_id, word)
);
CREATE INDEX idx_word_stats_user_chat_cnt ON word_stats (chat_id, user_id, cnt DESC);

CREATE TABLE chat_word_stats (
    chat_id BIGINT NOT NULL,
    word    TEXT NOT NULL,
    cnt     BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (chat_id, word)
);
CREATE INDEX idx_chat_word_top ON chat_word_stats (chat_id, cnt DESC);

CREATE TABLE user_word_stats (
    user_id BIGINT NOT NULL,
    word    TEXT NOT NULL,
    cnt     BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (user_id, word)
);
CREATE INDEX idx_user_word_top ON user_word_stats (user_id, cnt DESC);

CREATE TABLE global_word_stats (
    word TEXT PRIMARY KEY,
    cnt  BIGINT NOT NULL DEFAULT 0
);
CREATE INDEX idx_global_word_top ON global_word_stats (cnt DESC);

-- 4. Per-Chat & Per-User Media/Message Counters (/stat, /me)
CREATE TABLE user_chat_counters (
    chat_id          BIGINT NOT NULL,
    user_id          BIGINT NOT NULL,
    msg_count        BIGINT NOT NULL DEFAULT 0,
    word_count       BIGINT NOT NULL DEFAULT 0,
    char_count       BIGINT NOT NULL DEFAULT 0,
    emoji_count      BIGINT NOT NULL DEFAULT 0,
    command_count    BIGINT NOT NULL DEFAULT 0,
    photo_count      BIGINT NOT NULL DEFAULT 0,
    video_count      BIGINT NOT NULL DEFAULT 0,
    voice_count      BIGINT NOT NULL DEFAULT 0,
    video_note_count BIGINT NOT NULL DEFAULT 0,
    sticker_count    BIGINT NOT NULL DEFAULT 0,
    gif_count        BIGINT NOT NULL DEFAULT 0,
    doc_count        BIGINT NOT NULL DEFAULT 0,
    reply_count      BIGINT NOT NULL DEFAULT 0,
    forward_count    BIGINT NOT NULL DEFAULT 0,
    last_msg_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (chat_id, user_id)
);
CREATE INDEX idx_ucc_chat_msgs ON user_chat_counters (chat_id, msg_count DESC);
CREATE INDEX idx_ucc_user ON user_chat_counters (user_id);

-- 5. Reputation System (+ / -, -10..10, self-cost, dynamic cooldown, custom triggers)
CREATE TABLE rep_balances (
    chat_id       BIGINT NOT NULL,
    user_id       BIGINT NOT NULL,
    balance       BIGINT NOT NULL DEFAULT 0,
    given_pos     BIGINT NOT NULL DEFAULT 0,
    given_neg     BIGINT NOT NULL DEFAULT 0,
    recv_pos      BIGINT NOT NULL DEFAULT 0,
    recv_neg      BIGINT NOT NULL DEFAULT 0,
    last_given_at TIMESTAMPTZ,
    PRIMARY KEY (chat_id, user_id)
);
CREATE INDEX idx_rep_chat_balance ON rep_balances (chat_id, balance DESC);

CREATE TABLE rep_cooldowns (
    chat_id        BIGINT NOT NULL,
    giver_id       BIGINT NOT NULL,
    cooldown_until TIMESTAMPTZ NOT NULL,
    last_delta     INTEGER NOT NULL DEFAULT 1,
    updated_at     TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (chat_id, giver_id)
);

CREATE TABLE rep_triggers (
    id           BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    chat_id      BIGINT NOT NULL, -- 0 = global default; chat_id != 0 = per-chat custom set
    trigger_text TEXT NOT NULL,
    delta        INTEGER NOT NULL CHECK (delta IN (-1, 1)),
    is_emoji     BOOLEAN NOT NULL DEFAULT FALSE,
    UNIQUE (chat_id, trigger_text, delta, is_emoji)
);
CREATE INDEX idx_rep_triggers_chat ON rep_triggers (chat_id, is_emoji, delta);

CREATE TABLE rep_ledger (
    id           BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    chat_id      BIGINT NOT NULL,
    giver_id     BIGINT NOT NULL,
    target_id    BIGINT NOT NULL,
    message_id   INTEGER NOT NULL,
    delta        INTEGER NOT NULL,
    self_cost    INTEGER NOT NULL DEFAULT 0,
    trigger_text TEXT NOT NULL,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_rep_ledger_chat_time ON rep_ledger (chat_id, created_at DESC);

-- 6. Toxic State & Hidden Mechanics (#toxic)
CREATE TABLE toxic_state (
    chat_id             BIGINT PRIMARY KEY,
    current_user_id     BIGINT,
    assigned_by_user_id BIGINT,
    assigned_at         TIMESTAMPTZ,
    cooldown_until      TIMESTAMPTZ NOT NULL DEFAULT TO_TIMESTAMP(0),
    last_event_kind     TEXT,
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE toxic_user_stats (
    chat_id             BIGINT NOT NULL,
    user_id             BIGINT NOT NULL,
    times_crowned       INTEGER NOT NULL DEFAULT 0,
    total_secs_held     BIGINT NOT NULL DEFAULT 0,
    steals              INTEGER NOT NULL DEFAULT 0,
    backfires           INTEGER NOT NULL DEFAULT 0,
    contagions          INTEGER NOT NULL DEFAULT 0,
    knockoffs           INTEGER NOT NULL DEFAULT 0,
    user_cooldown_until TIMESTAMPTZ NOT NULL DEFAULT TO_TIMESTAMP(0),
    PRIMARY KEY (chat_id, user_id)
);

CREATE TABLE toxic_events (
    id         BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    chat_id    BIGINT NOT NULL,
    actor_id   BIGINT NOT NULL,
    target_id  BIGINT,
    event_kind TEXT NOT NULL, -- 'assign'|'transfer'|'steal'|'self_nom'|'backfire'|'contagion'|'knockoff'
    roll_bps   INTEGER,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_toxic_events_chat ON toxic_events (chat_id, created_at DESC);

-- 7. Anti-Profanity Challenge (/nofuck_challenge, in-group only — zero DMs)
CREATE TABLE nofuck_challenges (
    chat_id     BIGINT NOT NULL,
    user_id     BIGINT NOT NULL,
    active      BOOLEAN NOT NULL DEFAULT FALSE,
    started_at  TIMESTAMPTZ,
    best_secs   BIGINT NOT NULL DEFAULT 0,
    attempts    INTEGER NOT NULL DEFAULT 0,
    violations  INTEGER NOT NULL DEFAULT 0,
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (chat_id, user_id)
);
CREATE INDEX idx_nofuck_chat_best ON nofuck_challenges (chat_id, best_secs DESC);

-- 8. Jokes Cache (/anek)
CREATE TABLE anek_cache (
    id             BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    content_hash   TEXT NOT NULL UNIQUE,
    body           TEXT NOT NULL,
    source_url     TEXT,
    fetched_at     TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    last_served_at TIMESTAMPTZ,
    serve_count    INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX idx_anek_lru ON anek_cache (serve_count ASC, last_served_at ASC NULLS FIRST);

-- 9. GIF & Sticker Pools + Ratings (/gif, /gfi, /sfi, /sif)
CREATE TABLE media_pool (
    id               BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    pool_kind        TEXT NOT NULL CHECK (pool_kind IN ('gif', 'sticker')),
    file_unique_id   TEXT NOT NULL UNIQUE,
    file_id          TEXT NOT NULL,
    source_chat_id   BIGINT,
    added_by_user_id BIGINT,
    status           TEXT NOT NULL DEFAULT 'unreviewed' CHECK (status IN ('unreviewed', 'approved', 'banned')),
    usage_count      BIGINT NOT NULL DEFAULT 1,
    score            INTEGER NOT NULL DEFAULT 0,
    upvotes          INTEGER NOT NULL DEFAULT 0,
    downvotes        INTEGER NOT NULL DEFAULT 0,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at       TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_media_pool_lookup ON media_pool (pool_kind, status, score DESC, usage_count DESC);

CREATE TABLE media_votes (
    media_id   BIGINT NOT NULL REFERENCES media_pool(id) ON DELETE CASCADE,
    user_id    BIGINT NOT NULL,
    vote       SMALLINT NOT NULL CHECK (vote IN (-1, 1)),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (media_id, user_id)
);

CREATE TABLE bot_sent_media (
    chat_id    BIGINT NOT NULL,
    message_id INTEGER NOT NULL,
    media_id   BIGINT NOT NULL REFERENCES media_pool(id) ON DELETE CASCADE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (chat_id, message_id)
);
CREATE INDEX idx_bot_sent_media_gc ON bot_sent_media (created_at);

-- 10. Optional /rule audio episodes tracking
CREATE TABLE rule_episodes_sent (
    user_id  BIGINT NOT NULL,
    filename TEXT NOT NULL,
    sent_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (user_id, filename)
);

-- 11. QuotLy Settings (default dark-glass theme only), Sticker Packs, Disk Cache Index
CREATE TABLE quote_settings (
    scope_id        BIGINT PRIMARY KEY, -- >0 user DM, <0 group chat
    output_format   TEXT NOT NULL DEFAULT 'webp' CHECK (output_format IN ('webp', 'png')),
    scale           REAL NOT NULL DEFAULT 2.0,
    include_reply   BOOLEAN NOT NULL DEFAULT FALSE,
    include_media   BOOLEAN NOT NULL DEFAULT FALSE,
    smart_crop      BOOLEAN NOT NULL DEFAULT FALSE,
    show_role_badge BOOLEAN NOT NULL DEFAULT TRUE,
    sticker_emoji   TEXT NOT NULL DEFAULT '💜',
    active_pack_id  BIGINT,
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE sticker_packs (
    id            BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    chat_id       BIGINT NOT NULL,
    owner_user_id BIGINT NOT NULL,
    pack_name     TEXT NOT NULL UNIQUE,
    pack_title    TEXT NOT NULL,
    sticker_count INTEGER NOT NULL DEFAULT 0,
    is_active     BOOLEAN NOT NULL DEFAULT TRUE,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_sticker_packs_chat ON sticker_packs (chat_id, is_active DESC, id DESC);

CREATE TABLE sticker_pack_items (
    id                     BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    pack_id                BIGINT NOT NULL REFERENCES sticker_packs(id) ON DELETE CASCADE,
    sticker_file_id        TEXT NOT NULL,
    sticker_file_unique_id TEXT NOT NULL,
    source_chat_id         BIGINT,
    source_message_id      INTEGER,
    added_by_user_id       BIGINT,
    created_at             TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_spi_file_unique ON sticker_pack_items (sticker_file_unique_id);

CREATE TABLE disk_cache_index (
    cache_key        TEXT PRIMARY KEY,
    file_unique_id   TEXT,
    local_path       TEXT NOT NULL,
    expires_at       TIMESTAMPTZ NOT NULL,
    last_accessed_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_disk_cache_lru ON disk_cache_index (last_accessed_at ASC);
