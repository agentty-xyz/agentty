-- A command the user approved, by answering the session's question, to run
-- outside the native sandbox: for the session's next turn only, or for the
-- rest of the session. Each command has one row; a session-wide approval is
-- never narrowed back to one turn.
CREATE TABLE session_sandbox_escape (
    session_id TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    command TEXT NOT NULL CHECK (length(trim(command)) > 0),
    scope TEXT NOT NULL CHECK (scope IN ('next_turn', 'session')),
    PRIMARY KEY (session_id, command)
);
