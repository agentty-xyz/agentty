-- The name and email the user allowed node commits to be published under,
-- as the confirmation showed them. Node commits are written and committed
-- under them, and a commit under another identity is not published. Both
-- are NULL for a decision recorded before they were kept, which allows
-- nothing until the user decides again.
ALTER TABLE session_node_publish ADD COLUMN commit_name TEXT;
ALTER TABLE session_node_publish ADD COLUMN commit_email TEXT;
