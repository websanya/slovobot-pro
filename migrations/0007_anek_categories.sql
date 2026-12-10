ALTER TABLE anek_cache ADD COLUMN IF NOT EXISTS category TEXT NOT NULL DEFAULT 'random';
ALTER TABLE anek_cache DROP CONSTRAINT IF EXISTS anek_cache_content_hash_key;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conrelid = 'anek_cache'::regclass AND conname = 'anek_cache_category_check'
    ) THEN
        ALTER TABLE anek_cache ADD CONSTRAINT anek_cache_category_check
            CHECK (category IN ('random', 'fresh', 'best', 'old'));
    END IF;
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conrelid = 'anek_cache'::regclass AND conname = 'anek_cache_category_hash_key'
    ) THEN
        ALTER TABLE anek_cache ADD CONSTRAINT anek_cache_category_hash_key
            UNIQUE (category, content_hash);
    END IF;
END $$;

DROP INDEX IF EXISTS idx_anek_lru;
CREATE INDEX IF NOT EXISTS idx_anek_category_lru
    ON anek_cache (category, serve_count ASC, last_served_at ASC NULLS FIRST, id ASC);
