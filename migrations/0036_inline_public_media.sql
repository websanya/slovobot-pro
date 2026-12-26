-- Batch I1 (Issue #61): inline-public media for media_pool. Expand-only migration.
SET LOCAL lock_timeout = '5s';

ALTER TABLE media_pool
    ADD COLUMN IF NOT EXISTS inline_public BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS media_format TEXT,
    ADD COLUMN IF NOT EXISTS emoji TEXT,
    ADD COLUMN IF NOT EXISTS inline_tags TEXT,
    ADD COLUMN IF NOT EXISTS inline_approved_by BIGINT,
    ADD COLUMN IF NOT EXISTS inline_approved_at TIMESTAMPTZ;

-- Idempotent CHECK constraint: only known media formats, NULL allowed.
DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'media_pool_media_format_check'
    ) THEN
        ALTER TABLE media_pool
            ADD CONSTRAINT media_pool_media_format_check
            CHECK (
                media_format IN ('gif', 'mpeg4_gif', 'sticker_static', 'sticker_animated', 'sticker_video')
                OR media_format IS NULL
            );
    END IF;
END
$$;

-- Partial index for inline search over publicly visible media only.
-- Old rows keep inline_public = FALSE via the column default and are not indexed.
CREATE INDEX IF NOT EXISTS idx_media_pool_inline_public
    ON media_pool (pool_kind, rank_score DESC, id DESC)
    WHERE inline_public = TRUE AND status <> 'banned';
