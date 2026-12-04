-- Why the host recorded no `origin` remote for the session when it made the
-- session's worktree, in the host's own words, kept so the session can say
-- why publishing is unavailable. It is NULL when a remote was recorded, and
-- for a session older than this column. The host records a remote only at
-- that moment, before any agent works in the session, and never later, so a
-- session holding neither a remote nor a reason started before the record
-- existed; the note in migration 149 about a record at first use no longer
-- applies.
ALTER TABLE session ADD COLUMN remote_unavailable TEXT;
