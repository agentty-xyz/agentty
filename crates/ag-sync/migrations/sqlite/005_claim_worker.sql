-- The name of the account's worker a live claim was taken for, if any. A claim
-- taken without one keeps null. The migration only adds: no other row changes.

ALTER TABLE claim ADD COLUMN worker TEXT;
