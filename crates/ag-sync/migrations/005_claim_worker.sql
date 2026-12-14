-- The name of the account's worker a claim was taken for, if any. A claim taken
-- without one keeps null, and the index serves the read of an account's live
-- claims by worker, which a report of a worker makes. The migration only adds:
-- no other row changes.

ALTER TABLE claims ADD COLUMN worker TEXT COLLATE "C";

CREATE INDEX claims_live_by_worker ON claims (github_id, worker)
    WHERE worker IS NOT NULL AND ended_at_ms IS NULL;
