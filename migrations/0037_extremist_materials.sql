-- Expand-only migration for /achtung.
SET LOCAL lock_timeout = '5s';

CREATE TABLE extremist_materials (
    id INTEGER PRIMARY KEY,
    body TEXT NOT NULL
);

-- NULL: the chat is not subscribed. Otherwise the last material number posted there.
ALTER TABLE chats ADD COLUMN minjust_last_id INTEGER;
