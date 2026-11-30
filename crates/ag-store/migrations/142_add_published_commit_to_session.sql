-- The commit the session last put on the remote branch its
-- `published_upstream_ref` names. A push expects the remote branch to hold
-- exactly this commit, so it never overwrites one someone else pushed. It
-- is NULL until the session pushes, and for sessions published before it
-- was kept, whose pushes then never force.
ALTER TABLE session ADD COLUMN published_commit TEXT;
