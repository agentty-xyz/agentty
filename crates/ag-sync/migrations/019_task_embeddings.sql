-- Each task's embedding, as "Embeddings" in `docs/sync.md` describes: a
-- pgvector `vector` of no fixed length, so a model of another length needs no
-- migration, and the identifier of the model that made it, both set or both
-- null.
--
-- The release enables the `vector` extension on every deployed database, so
-- creating it is a no-op there; a test or local database gets it here. The
-- migration only adds two null columns, without a default, so no row is
-- rewritten, and the check, which reads every row once. It changes no row. It
-- waits at most five seconds for the table's lock, so a long transaction fails
-- the start, which the platform retries, instead of stalling every task write
-- behind it.

SET LOCAL lock_timeout = '5s';

CREATE EXTENSION IF NOT EXISTS vector;

ALTER TABLE tasks
    ADD COLUMN embedding vector,
    ADD COLUMN embedding_model TEXT,
    ADD CONSTRAINT tasks_embedding_model CHECK ((embedding IS NULL) = (embedding_model IS NULL));
