-- The addresses of the session's `origin` remote as the host recorded them:
-- the one it fetches from, and the ones a push goes to, one per line, every
-- local path made absolute. The host records them when it makes the
-- session's worktree, before any agent works in it, and from then on its
-- pushes and remote reads for the session reach only these addresses,
-- whatever the repository's configuration says. Both are NULL until then;
-- for a session older than these columns, or whose repository had no
-- `origin` when its worktree was made, the host records them the first time
-- it reaches the remote, and refuses a local path at that point.
ALTER TABLE session ADD COLUMN remote_fetch_url TEXT;
ALTER TABLE session ADD COLUMN remote_push_urls TEXT;
