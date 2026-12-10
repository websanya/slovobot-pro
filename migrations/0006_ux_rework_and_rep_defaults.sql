DROP TABLE IF EXISTS rule_episodes_sent;

DELETE FROM rep_triggers
WHERE chat_id = 0
  AND NOT (
      (trigger_text = '+' AND delta = 1 AND is_emoji = FALSE)
   OR (trigger_text = '-' AND delta = -1 AND is_emoji = FALSE)
  );

INSERT INTO rep_triggers (chat_id, trigger_text, delta, is_emoji)
VALUES
    (0, '+', 1, FALSE),
    (0, '-', -1, FALSE)
ON CONFLICT (chat_id, trigger_text, delta, is_emoji) DO NOTHING;

ALTER TABLE quote_settings
    ALTER COLUMN include_reply SET DEFAULT TRUE,
    ALTER COLUMN include_media SET DEFAULT TRUE;

ALTER TABLE quote_settings
    DROP CONSTRAINT IF EXISTS quote_settings_output_format_check;
ALTER TABLE quote_settings
    ADD CONSTRAINT quote_settings_output_format_check
    CHECK (output_format IN ('webp', 'img', 'png'));
