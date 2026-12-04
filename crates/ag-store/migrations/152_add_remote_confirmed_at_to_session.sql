-- When the user confirmed the remote addresses recorded for the session, or
-- when the session started with addresses equal to the project's confirmed
-- remote. NULL means the addresses are recorded but unconfirmed: the session
-- fetches from and pushes to nothing until the user confirms them, and a
-- session recorded before this column starts that way. Nothing is backfilled
-- from a repository's current configuration.
ALTER TABLE session ADD COLUMN remote_confirmed_at INTEGER;
