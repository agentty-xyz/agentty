ALTER TABLE tokens
    ADD COLUMN project_key TEXT COLLATE "C",
    ADD COLUMN expires_at_ms BIGINT CHECK (expires_at_ms IS NULL OR expires_at_ms >= 0),
    ADD CONSTRAINT tokens_ephemeral_pair CHECK ((project_key IS NULL) = (expires_at_ms IS NULL));

CREATE INDEX tokens_expires_at_idx
    ON tokens (expires_at_ms)
    WHERE expires_at_ms IS NOT NULL;
