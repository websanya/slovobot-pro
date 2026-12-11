CREATE TABLE rep_reaction_votes (
    chat_id BIGINT NOT NULL,
    message_id INTEGER NOT NULL,
    giver_id BIGINT NOT NULL,
    PRIMARY KEY (chat_id, message_id, giver_id)
);

ALTER TABLE messages ADD COLUMN migrated_history BOOLEAN NOT NULL DEFAULT FALSE;

-- Earlier migrations did not preserve the original message namespace.
UPDATE messages AS m SET migrated_history = TRUE
FROM chat_migrations AS c
WHERE m.chat_id = c.new_chat_id AND m.created_at <= c.migrated_at;
