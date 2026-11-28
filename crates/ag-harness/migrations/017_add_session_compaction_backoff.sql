ALTER TABLE session ADD COLUMN compaction_failures INTEGER NOT NULL DEFAULT 0
    CHECK (compaction_failures >= 0);
ALTER TABLE session ADD COLUMN compaction_retry_at INTEGER NOT NULL DEFAULT 0;
