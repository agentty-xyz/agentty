-- One automatic orchestrator turn: a turn the host starts without the user,
-- once its session is quiescent, on the settlement events no turn claimed.
-- `batch_id` is the turn's batch: the events it shows carry it as their
-- `claimed_batch_id` from the moment the turn is queued, and the directives
-- it sends carry it too. `state` is `queued` until the turn persists
-- (`finished`), or until it fails, is canceled, or a restart ends it
-- (`released`); the events of a released turn never start another
-- automatic turn and show in the next user turn's brief instead.
-- `is_counted` is whether the turn counts toward the session's automatic
-- turns in a row: set when it is queued, and cleared when it ends having
-- applied no directive. `ended_at` is when it finished or was released,
-- in Unix seconds, and `NULL` while it is queued. Rows disappear with their
-- session.
CREATE TABLE session_orchestration_automatic_turn (
    batch_id TEXT PRIMARY KEY NOT NULL CHECK (length(trim(batch_id)) > 0),
    session_id TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    state TEXT NOT NULL CHECK (state IN ('queued', 'finished', 'released')),
    is_counted INTEGER NOT NULL DEFAULT 1 CHECK (is_counted IN (0, 1)),
    created_at INTEGER NOT NULL,
    ended_at INTEGER
);
-- Claims and briefs look up the turns of one session by state.
CREATE INDEX session_orchestration_automatic_turn_session_id_state_idx
    ON session_orchestration_automatic_turn (session_id, state);
-- Startup releases the turns a previous run left queued, in every session.
CREATE INDEX session_orchestration_automatic_turn_state_idx
    ON session_orchestration_automatic_turn (state);

-- Whether the host may start automatic turns in the session at all; the
-- user switches them off for one session.
ALTER TABLE session_orchestration
ADD COLUMN is_automatic_turn_enabled INTEGER NOT NULL DEFAULT 1
    CHECK (is_automatic_turn_enabled IN (0, 1));

-- The flag says that automatic turns stopped, at their cap or for a pool
-- too low for one, and that the user was told; it no longer means the cap
-- alone.
ALTER TABLE session_orchestration
RENAME COLUMN is_automatic_turn_cap_announced TO is_automatic_turn_stop_announced;
