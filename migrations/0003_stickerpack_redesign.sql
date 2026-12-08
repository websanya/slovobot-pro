-- slovobot-pro QuotLy 1:1 stickerpack management and group->supergroup migration support

ALTER TABLE sticker_packs
    ADD COLUMN IF NOT EXISTS pack_index INTEGER,
    ADD COLUMN IF NOT EXISTS is_deleted BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS owner_unreachable BOOLEAN NOT NULL DEFAULT FALSE;

WITH numbered AS (
    SELECT id, ROW_NUMBER() OVER (PARTITION BY chat_id ORDER BY id ASC)::INTEGER AS rn
    FROM sticker_packs
)
UPDATE sticker_packs sp
SET pack_index = n.rn
FROM numbered n
WHERE sp.id = n.id AND sp.pack_index IS NULL;

ALTER TABLE sticker_packs
    ALTER COLUMN pack_index SET NOT NULL;

CREATE UNIQUE INDEX IF NOT EXISTS idx_sticker_packs_chat_index
    ON sticker_packs (chat_id, pack_index);

-- Idempotent log of Telegram group -> supergroup chat_id upgrades
CREATE TABLE IF NOT EXISTS chat_migrations (
    old_chat_id BIGINT PRIMARY KEY,
    new_chat_id BIGINT NOT NULL,
    migrated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
