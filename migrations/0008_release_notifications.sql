ALTER TABLE chats
    ADD COLUMN release_notifications BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN release_notification_version INTEGER[],
    ADD CONSTRAINT release_notifications_require_version
        CHECK (NOT release_notifications OR release_notification_version IS NOT NULL);
