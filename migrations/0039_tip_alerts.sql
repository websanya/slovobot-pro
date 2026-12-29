-- Owner tip alerts: queue one owner notification when a tip becomes paid.
-- Existing paid tips keep owner_alert_after NULL (no backfill).
ALTER TABLE support_star_tips
    ADD COLUMN owner_alert_after TIMESTAMPTZ;

CREATE INDEX support_star_tips_owner_alert_due
    ON support_star_tips (bot_id, owner_alert_after)
    WHERE owner_alert_after IS NOT NULL;
