-- A node withdrawn before it ever started. Like graph cancellation, this is
-- control intent beside the immutable snapshots: it changes no revision, so
-- lineage and pinned inputs stay exact. One withdrawal takes the named node
-- and its unstarted dependents, one row each; the action identity is the
-- idempotency key, so redelivery never withdraws twice.
CREATE TABLE execution_graph_node_withdrawal (
    execution_graph_id TEXT NOT NULL REFERENCES execution_graph(id) ON DELETE CASCADE,
    node_id TEXT NOT NULL,
    action_id TEXT NOT NULL CHECK (length(trim(action_id)) > 0),
    actor TEXT NOT NULL CHECK (length(trim(actor)) > 0),
    requested_node_id TEXT NOT NULL,
    recorded_at INTEGER NOT NULL,
    PRIMARY KEY (execution_graph_id, node_id)
);
CREATE INDEX execution_graph_node_withdrawal_action_id_idx
    ON execution_graph_node_withdrawal (action_id);
