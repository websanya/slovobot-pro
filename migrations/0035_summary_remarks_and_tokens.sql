-- 0035_summary_remarks_and_tokens.sql
-- Issue #62 subtask 2A: daily-summary remarks toggle + per-run token/cost telemetry.
-- Strictly expand-only and idempotent: safe to re-run and safe for app rollback
-- to v1.13.0 (sqlx `ignore_missing = true`).

SET LOCAL lock_timeout = '5s';

-- 1. Per-chat toggle for remark-enabled daily summaries (default off; additive only).
ALTER TABLE chats
    ADD COLUMN IF NOT EXISTS daily_summary_remarks_enabled BOOLEAN NOT NULL DEFAULT FALSE;

-- 2. Per-run token breakdown & billing telemetry on analytics.ai_summary_runs.
--    All eight columns are nullable with no defaults: rows inserted before this
--    migration and runs whose provider did not report usage stay NULL.
--    Cost columns are integer microdollars (aligned with analytics.llm_usage_daily).
ALTER TABLE analytics.ai_summary_runs
    ADD COLUMN IF NOT EXISTS cached_tokens INTEGER,
    ADD COLUMN IF NOT EXISTS reasoning_tokens INTEGER,
    ADD COLUMN IF NOT EXISTS visible_output_tokens INTEGER,
    ADD COLUMN IF NOT EXISTS billed_tokens_in BIGINT,
    ADD COLUMN IF NOT EXISTS billed_tokens_out BIGINT,
    ADD COLUMN IF NOT EXISTS attempts_count SMALLINT,
    ADD COLUMN IF NOT EXISTS shadow_cost_musd BIGINT,
    ADD COLUMN IF NOT EXISTS cash_cost_musd BIGINT;

-- 3. Grafana view: ALL pre-existing columns kept in the exact original order,
--    new telemetry columns appended at the end (no breaking change for dashboards).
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
    r.cash_cost_musd
FROM analytics.ai_summary_runs r
LEFT JOIN chats c ON c.chat_id = r.chat_id;

-- 4. Re-grant read access to grafana_ro (idempotent; no-op if the role is absent).
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'grafana_ro') THEN
        GRANT SELECT ON analytics.ai_summary_runs, analytics.ai_summary_runs_v TO grafana_ro;
    END IF;
END
$$;
