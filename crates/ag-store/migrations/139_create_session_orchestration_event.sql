-- One settlement in an orchestrated session's graphs that its orchestrator
-- should hear about: a node that succeeded, failed, or asked a question, or a
-- graph that completed. The host records it from the stored state of the
-- graph, once per execution, so a repeated or restarted reconcile records
-- nothing twice, and only from executions created once the session began to
-- orchestrate, at its `enabled_at`; `execution` names the settled execution,
-- or the revision for a completed graph. `excerpt` is the bounded, cleaned
-- text the next brief shows. `notice` is the chat's account of it, appended
-- to the transcript in the transaction that sets `is_announced`; an event
-- without one is announced by another notice.
-- `claimed_batch_id` names the orchestrator turn whose brief showed the event,
-- set when that turn persists, so no later brief shows it again. Rows disappear
-- with their session.
CREATE TABLE session_orchestration_event (
    id INTEGER PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (
        kind IN ('node_succeeded', 'node_failed', 'node_asked', 'graph_settled')
    ),
    graph_id TEXT NOT NULL CHECK (length(trim(graph_id)) > 0),
    node_id TEXT NOT NULL DEFAULT '',
    execution TEXT NOT NULL CHECK (length(trim(execution)) > 0),
    excerpt TEXT NOT NULL DEFAULT '',
    notice TEXT,
    is_announced INTEGER NOT NULL DEFAULT 0 CHECK (is_announced IN (0, 1)),
    claimed_batch_id TEXT,
    created_at INTEGER NOT NULL,
    claimed_at INTEGER,
    UNIQUE (session_id, kind, graph_id, node_id, execution)
);
-- Briefs read the unclaimed events of one session.
CREATE INDEX session_orchestration_event_session_id_claimed_batch_id_idx
    ON session_orchestration_event (session_id, claimed_batch_id);
-- The chat announces the unannounced events of one session.
CREATE INDEX session_orchestration_event_session_id_is_announced_idx
    ON session_orchestration_event (session_id, is_announced);
