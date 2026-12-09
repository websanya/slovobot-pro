-- slovobot-pro rich QuotLy features: glass/classic style, partial quotes, albums,
-- special message payloads, Forum topic names, and usage-based group sticker top

ALTER TABLE messages
    ADD COLUMN IF NOT EXISTS media_group_id TEXT,
    ADD COLUMN IF NOT EXISTS special_payload JSONB;

CREATE INDEX IF NOT EXISTS idx_messages_chat_media_group
    ON messages (chat_id, media_group_id, message_id ASC)
    WHERE media_group_id IS NOT NULL;

ALTER TABLE quote_settings
    ADD COLUMN IF NOT EXISTS bubble_style TEXT NOT NULL DEFAULT 'glass'
        CHECK (bubble_style IN ('glass', 'classic')),
    ADD COLUMN IF NOT EXISTS backdrop_style TEXT NOT NULL DEFAULT 'aurora'
        CHECK (backdrop_style IN ('aurora', 'mesh', 'doodle')),
    ADD COLUMN IF NOT EXISTS partial_quote_mode TEXT NOT NULL DEFAULT 'framed'
        CHECK (partial_quote_mode IN ('framed', 'plain', 'off')),
    ADD COLUMN IF NOT EXISTS show_topic_badge BOOLEAN NOT NULL DEFAULT TRUE;

-- Cache Forum topic titles from forum_topic_created / forum_topic_edited service updates
CREATE TABLE IF NOT EXISTS forum_topics (
    chat_id    BIGINT NOT NULL,
    thread_id  INTEGER NOT NULL,
    name       TEXT NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (chat_id, thread_id)
);

-- Usage-based group sticker leaderboard (strictly usage counts, zero upvote/downvote ratings)
CREATE TABLE IF NOT EXISTS sticker_usage (
    chat_id        BIGINT NOT NULL,
    file_unique_id TEXT NOT NULL,
    file_id        TEXT NOT NULL,
    set_name       TEXT,
    emoji          TEXT,
    is_animated    BOOLEAN NOT NULL DEFAULT FALSE,
    is_video       BOOLEAN NOT NULL DEFAULT FALSE,
    use_count      BIGINT NOT NULL DEFAULT 1,
    last_used_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (chat_id, file_unique_id)
);

CREATE INDEX IF NOT EXISTS idx_sticker_usage_top
    ON sticker_usage (chat_id, use_count DESC, last_used_at DESC);
