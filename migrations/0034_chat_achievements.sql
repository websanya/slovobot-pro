-- 0034_chat_achievements.sql
-- v1.13.0: chat achievements system. Strictly expand-only and idempotent so a rollback
-- to v1.12.2 continues working cleanly.

SET LOCAL lock_timeout = '5s';

CREATE TABLE IF NOT EXISTS chat_achievements (
    chat_id        BIGINT NOT NULL REFERENCES chats(chat_id) ON DELETE CASCADE,
    user_id        BIGINT NOT NULL,
    achievement_id TEXT NOT NULL,
    level          SMALLINT NOT NULL DEFAULT 1 CHECK (level BETWEEN 1 AND 3),
    unlocked_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    notified_at    TIMESTAMPTZ,
    backfilled     BOOLEAN NOT NULL DEFAULT FALSE,
    PRIMARY KEY (chat_id, user_id, achievement_id, level)
);

CREATE INDEX IF NOT EXISTS idx_chat_achievements_pending
    ON chat_achievements (chat_id, unlocked_at)
    WHERE notified_at IS NULL AND NOT backfilled;

CREATE TABLE IF NOT EXISTS chat_achievement_mutes (
    chat_id BIGINT NOT NULL REFERENCES chats(chat_id) ON DELETE CASCADE,
    user_id BIGINT NOT NULL,
    PRIMARY KEY (chat_id, user_id)
);

ALTER TABLE sticker_pack_items
    ADD COLUMN IF NOT EXISTS author_user_id BIGINT;

CREATE INDEX IF NOT EXISTS idx_spi_pack_id
    ON sticker_pack_items (pack_id);

CREATE INDEX IF NOT EXISTS idx_spi_added_by
    ON sticker_pack_items (added_by_user_id)
    WHERE added_by_user_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_spi_author
    ON sticker_pack_items (author_user_id)
    WHERE author_user_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_rep_ledger_pos_giver
    ON rep_ledger (chat_id, giver_id, target_id)
    WHERE delta > 0;

CREATE INDEX IF NOT EXISTS idx_rep_ledger_pos_target
    ON rep_ledger (chat_id, target_id, giver_id)
    WHERE delta > 0;

CREATE TABLE IF NOT EXISTS user_chat_achievement_progress (
    chat_id                  BIGINT NOT NULL REFERENCES chats(chat_id) ON DELETE CASCADE,
    user_id                  BIGINT NOT NULL,
    first_msg_at             TIMESTAMPTZ,
    synced_through_day       DATE,
    last_active_day          DATE,
    active_days_total        INT NOT NULL DEFAULT 0,
    capped_msg_total         INT NOT NULL DEFAULT 0,
    comeback_post_pause_days SMALLINT NOT NULL DEFAULT 0,
    PRIMARY KEY (chat_id, user_id)
);

-- Keep ACCESS EXCLUSIVE on `chats` at the very end so index builds never hold it.
ALTER TABLE chats
    ADD COLUMN IF NOT EXISTS achievement_delivery TEXT NOT NULL DEFAULT 'summary';

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1
        FROM pg_constraint
        WHERE conname = 'chats_achievement_delivery_check'
          AND conrelid = 'chats'::regclass
    ) THEN
        ALTER TABLE chats
            ADD CONSTRAINT chats_achievement_delivery_check
            CHECK (achievement_delivery IN ('off', 'summary', 'rare', 'all_ephemeral'));
    END IF;
END
$$;
