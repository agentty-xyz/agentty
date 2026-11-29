-- One graph directive an orchestrator turn sent, as the host validated it
-- against the turn's status brief. The turn's persistence inserts each
-- directive of its batch as `pending` or `refused`; the host then applies
-- each pending one, at most once, and records where it stands. A cancel
-- waits as `awaiting_confirmation` until the user confirms or declines it.
-- `is_reported` says whether a later brief showed the latest state. Rows
-- disappear with their session.
CREATE TABLE session_orchestration_directive (
    batch_id TEXT NOT NULL CHECK (length(trim(batch_id)) > 0),
    position INTEGER NOT NULL CHECK (position >= 0),
    session_id TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    directive TEXT NOT NULL,
    state TEXT NOT NULL CHECK (
        state IN (
            'pending',
            'applied',
            'refused',
            'awaiting_confirmation',
            'confirmed',
            'declined'
        )
    ),
    detail TEXT NOT NULL DEFAULT '',
    is_reported INTEGER NOT NULL DEFAULT 0 CHECK (is_reported IN (0, 1)),
    created_at INTEGER NOT NULL,
    settled_at INTEGER,
    PRIMARY KEY (batch_id, position)
);
CREATE INDEX session_orchestration_directive_session_id_state_idx
    ON session_orchestration_directive (session_id, state);
-- Startup refuses every pending directive across sessions.
CREATE INDEX session_orchestration_directive_state_idx
    ON session_orchestration_directive (state);

-- A user-initiated increase of a session's provider-call pool. The pool's
-- `provider_call_pool_limit` includes every extension. The extension
-- identity is the action's idempotency key: redelivery never adds calls
-- twice.
CREATE TABLE session_orchestration_pool_extension (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(trim(id)) > 0),
    session_id TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    additional_provider_call_count INTEGER NOT NULL
        CHECK (additional_provider_call_count > 0),
    created_at INTEGER NOT NULL
);
CREATE INDEX session_orchestration_pool_extension_session_id_idx
    ON session_orchestration_pool_extension (session_id);
