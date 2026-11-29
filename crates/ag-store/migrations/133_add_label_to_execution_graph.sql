-- A graph's short purpose label, kept beside its snapshot so stored snapshots
-- and expansion records keep their bytes. The host cleans it before storing;
-- graphs saved before labels existed, and unlabeled ones, read as NULL.
ALTER TABLE execution_graph ADD COLUMN label TEXT
    CHECK (label IS NULL OR (length(trim(label)) > 0 AND length(label) <= 48));
