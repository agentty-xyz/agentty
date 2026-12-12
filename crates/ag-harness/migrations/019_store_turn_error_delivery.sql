-- A turn that failed on a model request records how many times the request
-- was sent and how long it waited between those attempts in total, in
-- milliseconds, when the request reported them. Turns recorded before this
-- migration, and failures without them, keep NULL and read as unknown.
ALTER TABLE session_turn ADD COLUMN error_attempts INTEGER
    CHECK (error_attempts IS NULL OR error_attempts >= 0);
ALTER TABLE session_turn ADD COLUMN error_retry_wait_ms INTEGER
    CHECK (error_retry_wait_ms IS NULL OR error_retry_wait_ms >= 0);
