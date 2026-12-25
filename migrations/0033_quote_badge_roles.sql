-- 0033_quote_badge_roles.sql
-- v1.12.1: colored role/tag badges for /q. Expand-only: adds nullable
-- tg_member_role / tg_badge_color to chat_members. is_tg_admin and
-- tg_admin_title stay untouched so a rollback to v1.12.0 keeps working.

SET LOCAL lock_timeout = '5s';

ALTER TABLE chat_members
    ADD COLUMN IF NOT EXISTS tg_member_role TEXT,
    ADD COLUMN IF NOT EXISTS tg_badge_color TEXT;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1
        FROM pg_constraint
        WHERE conname = 'chat_members_tg_member_role_check'
          AND conrelid = 'chat_members'::regclass
    ) THEN
        ALTER TABLE chat_members
            ADD CONSTRAINT chat_members_tg_member_role_check
            CHECK (tg_member_role IS NULL OR tg_member_role IN ('owner', 'admin', 'member'));
    END IF;
END
$$;
