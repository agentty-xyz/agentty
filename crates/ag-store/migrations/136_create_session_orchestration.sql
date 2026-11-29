-- A session whose chat turns orchestrate its execution graphs. The row is
-- inserted, once, by the approval of the session's first graph proposal;
-- sessions without one keep plain chat turns. It holds the provider-call
-- pool the orchestrator allots from and the automatic turns it has used.
-- Rows disappear with their session.
CREATE TABLE session_orchestration (
    session_id TEXT PRIMARY KEY NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    is_enabled INTEGER NOT NULL DEFAULT 1 CHECK (is_enabled IN (0, 1)),
    provider_call_pool_limit INTEGER NOT NULL DEFAULT 200
        CHECK (provider_call_pool_limit > 0),
    provider_call_allotted_count INTEGER NOT NULL DEFAULT 0
        CHECK (provider_call_allotted_count >= 0),
    automatic_turn_count INTEGER NOT NULL DEFAULT 0 CHECK (automatic_turn_count >= 0),
    is_automatic_turn_cap_announced INTEGER NOT NULL DEFAULT 0
        CHECK (is_automatic_turn_cap_announced IN (0, 1)),
    enabled_at INTEGER NOT NULL
);
