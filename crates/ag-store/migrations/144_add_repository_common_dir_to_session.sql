-- The common Git directory of the repository the session's node worktrees
-- are made from, with every link resolved, as the host read it when it made
-- the first of them. Node publishing reads and pushes objects only from
-- this directory. It is NULL until then; for sessions older than this
-- column, the host records it from the project's path the first time it
-- checks a node worktree.
ALTER TABLE session ADD COLUMN repository_common_dir TEXT;
