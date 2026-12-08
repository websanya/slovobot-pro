-- slovobot-pro PostgreSQL 19 performance, HOT-update, and per-chat isolation migration

-- 1. Drop unused / write-only tables
DROP TABLE IF EXISTS disk_cache_index;
DROP TABLE IF EXISTS global_word_stats;

-- 2. Drop duplicate and unused indexes (especially idx_ucc_chat_msgs which blocks HOT updates)
DROP INDEX IF EXISTS idx_messages_chat_msgid;
DROP INDEX IF EXISTS idx_messages_chat_reply;
DROP INDEX IF EXISTS idx_messages_file_unique;
DROP INDEX IF EXISTS idx_ucc_chat_msgs;

-- 3. Upgrade covering index for /🔥 24h recursive thread scan (Index-Only Scan)
DROP INDEX IF EXISTS idx_messages_chat_created;
CREATE INDEX idx_messages_chat_created
    ON messages (chat_id, created_at DESC)
    INCLUDE (message_id, reply_to_message_id, message_thread_id, user_id, is_topic_message);

-- 4. Enable HOT update headroom on hot-updated tables
ALTER TABLE user_chat_counters SET (fillfactor = 75);
ALTER TABLE chats SET (fillfactor = 80);
ALTER TABLE users SET (fillfactor = 80);
ALTER TABLE word_stats SET (fillfactor = 80);
ALTER TABLE chat_word_stats SET (fillfactor = 80);
ALTER TABLE user_word_stats SET (fillfactor = 80);

-- 5. Fix per-chat media_pool isolation (composite UNIQUE) and eliminate ORDER BY RANDOM()
ALTER TABLE media_pool
    ADD COLUMN IF NOT EXISTS rand_key DOUBLE PRECISION NOT NULL DEFAULT random(),
    ADD COLUMN IF NOT EXISTS rank_score BIGINT GENERATED ALWAYS AS (usage_count + GREATEST(score, 0)) STORED;

ALTER TABLE media_pool DROP CONSTRAINT IF EXISTS media_pool_file_unique_id_key;
UPDATE media_pool SET source_chat_id = 0 WHERE source_chat_id IS NULL;
ALTER TABLE media_pool ALTER COLUMN source_chat_id SET DEFAULT 0;
ALTER TABLE media_pool ALTER COLUMN source_chat_id SET NOT NULL;
ALTER TABLE media_pool
    ADD CONSTRAINT media_pool_chat_file_unique UNIQUE (source_chat_id, file_unique_id);

DROP INDEX IF EXISTS idx_media_pool_lookup;
CREATE INDEX idx_media_pool_chat_rand
    ON media_pool (pool_kind, status, source_chat_id, rand_key);
CREATE INDEX idx_media_pool_global_rand
    ON media_pool (pool_kind, status, rand_key);
CREATE INDEX idx_media_pool_sticker_rank
    ON media_pool (source_chat_id, rank_score DESC, rand_key)
    WHERE pool_kind = 'sticker' AND status <> 'banned';
CREATE INDEX idx_media_pool_sticker_rank_global
    ON media_pool (rank_score DESC, rand_key)
    WHERE pool_kind = 'sticker' AND status <> 'banned';

-- 6. Fast partial index for loading active /nofuck_challenge participants at startup
CREATE INDEX IF NOT EXISTS idx_nofuck_active
    ON nofuck_challenges (chat_id, user_id)
    WHERE active = TRUE;
