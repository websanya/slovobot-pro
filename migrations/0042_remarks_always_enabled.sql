SET LOCAL lock_timeout = '5s';

ALTER TABLE public.chats
    ALTER COLUMN daily_summary_remarks_enabled SET DEFAULT TRUE;

UPDATE public.chats
SET daily_summary_remarks_enabled = TRUE
WHERE daily_summary_remarks_enabled = FALSE;
