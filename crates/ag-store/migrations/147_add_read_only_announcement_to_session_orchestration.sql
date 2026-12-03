-- Whether the session's chat said, once, that its orchestrator's turns
-- only read and delegate: set by the first read-only orchestrator turn, so
-- every orchestrated session, including one that orchestrated before its
-- chat turns became read-only, is told exactly once.
ALTER TABLE session_orchestration
ADD COLUMN is_read_only_announced INTEGER NOT NULL DEFAULT 0
    CHECK (is_read_only_announced IN (0, 1));
