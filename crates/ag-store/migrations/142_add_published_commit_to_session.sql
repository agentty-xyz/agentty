-- The commit the session last put on the remote branch its
-- `published_upstream_ref` names. A push expects the remote branch to hold
-- exactly this commit. It is NULL until the session pushes, and for
-- sessions published before it was kept, whose pushes then replace the
-- remote branch only when it holds a commit the session branch's reflog
-- shows it once had as its tip, and otherwise never force.
ALTER TABLE session ADD COLUMN published_commit TEXT;
