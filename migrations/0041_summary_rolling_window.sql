SET LOCAL lock_timeout = '5s';

ALTER TABLE public.chats
    ADD COLUMN IF NOT EXISTS daily_summary_last_cutoff_at TIMESTAMPTZ;
