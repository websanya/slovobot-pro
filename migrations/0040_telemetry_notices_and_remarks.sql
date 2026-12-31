-- 0040_telemetry_notices_and_remarks.sql
-- Notice-deletion retry telemetry, hot-path sticker indexes, reaction vote
-- timestamps, daily-summary origin and remarks telemetry.
-- Strictly expand-only and idempotent: safe to re-run and safe for app rollback
-- (sqlx `ignore_missing = true`). Every new NOT NULL column has a default, so
-- INSERTs from older app versions keep working.
-- Indexes are built non-concurrently because the migration runs in a transaction:
-- writes to the indexed tables are blocked until commit. lock_timeout limits only
-- the wait for locks, not the build time.

SET LOCAL lock_timeout = '5s';

-- 1. Retry telemetry for bot event notice deletions.
ALTER TABLE public.bot_event_notice_deletions
    ADD COLUMN IF NOT EXISTS attempts SMALLINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS last_error_class TEXT;

CREATE INDEX IF NOT EXISTS idx_bot_event_notice_deletions_due
    ON public.bot_event_notice_deletions (next_attempt_at)
    WHERE NOT cancelled;

-- 2. Hot-path sticker indexes.
CREATE INDEX IF NOT EXISTS idx_sticker_packs_chat_active
    ON public.sticker_packs (chat_id)
    WHERE NOT is_deleted;

CREATE INDEX IF NOT EXISTS idx_sticker_pack_items_pack_added
    ON public.sticker_pack_items (pack_id, added_by_user_id);

CREATE INDEX IF NOT EXISTS idx_sticker_pack_items_pack_author
    ON public.sticker_pack_items (pack_id, author_user_id);

CREATE INDEX IF NOT EXISTS idx_sticker_pack_items_file_unique
    ON public.sticker_pack_items (sticker_file_unique_id);

-- 3. Reaction vote timestamps. Pre-existing rows get the migration time,
--    not the real vote time.
ALTER TABLE public.rep_reaction_votes
    ADD COLUMN IF NOT EXISTS created_at TIMESTAMPTZ NOT NULL DEFAULT NOW();

-- 4. Origin of the stored daily summary text. Pre-existing rows get 'llm'.
ALTER TABLE public.chat_daily_summaries
    ADD COLUMN IF NOT EXISTS origin TEXT NOT NULL DEFAULT 'llm';

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1
          FROM pg_catalog.pg_constraint
         WHERE conname = 'chat_daily_summaries_origin_check'
           AND conrelid = 'public.chat_daily_summaries'::regclass
    ) THEN
        ALTER TABLE public.chat_daily_summaries
            ADD CONSTRAINT chat_daily_summaries_origin_check
            CHECK (origin IN ('llm', 'fallback', 'template', 'regen'));
    END IF;
END
$$;

-- 5. Run origin and remarks telemetry. The remarks columns are nullable with no
--    defaults: older runs and runs without remarks data stay NULL.
ALTER TABLE analytics.ai_summary_runs
    ADD COLUMN IF NOT EXISTS origin TEXT NOT NULL DEFAULT 'scheduler',
    ADD COLUMN IF NOT EXISTS remarks_requested BOOLEAN,
    ADD COLUMN IF NOT EXISTS remarks_accepted SMALLINT,
    ADD COLUMN IF NOT EXISTS remarks_dropped SMALLINT;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1
          FROM pg_catalog.pg_constraint
         WHERE conname = 'ai_summary_runs_origin_check'
           AND conrelid = 'analytics.ai_summary_runs'::regclass
    ) THEN
        ALTER TABLE analytics.ai_summary_runs
            ADD CONSTRAINT ai_summary_runs_origin_check
            CHECK (origin IN ('scheduler', 'command', 'regen'));
    END IF;
END
$$;

-- 6. Grafana view: all 21 columns from 0035 kept in the exact original order,
--    new columns appended at the end (no breaking change for dashboards).
CREATE OR REPLACE VIEW analytics.ai_summary_runs_v AS
SELECT
    r.summary_date,
    r.chat_id,
    c.title            AS chat_title,
    r.provider,
    r.model,
    r.effort,
    r.status,
    r.messages_considered,
    r.tokens_in,
    r.tokens_out,
    r.latency_ms,
    r.error_class,
    r.created_at,
    r.cached_tokens,
    r.reasoning_tokens,
    r.visible_output_tokens,
    r.billed_tokens_in,
    r.billed_tokens_out,
    r.attempts_count,
    r.shadow_cost_musd,
    r.cash_cost_musd,
    r.origin,
    r.remarks_requested,
    r.remarks_accepted,
    r.remarks_dropped
FROM analytics.ai_summary_runs r
LEFT JOIN public.chats c ON c.chat_id = r.chat_id;

-- 7. Re-grant read access to grafana_ro (idempotent; no-op if the role is absent).
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = 'grafana_ro') THEN
        GRANT SELECT ON analytics.ai_summary_runs, analytics.ai_summary_runs_v TO grafana_ro;
    END IF;
END
$$;

-- 8. Best-effort pg_stat_statements for analytics.slow_queries(). Any failure
--    (missing package, insufficient privileges) is ignored. Collecting data also
--    requires pg_stat_statements in shared_preload_libraries.
DO $$
BEGIN
    CREATE EXTENSION IF NOT EXISTS pg_stat_statements;
EXCEPTION WHEN OTHERS THEN
    NULL;
END
$$;
