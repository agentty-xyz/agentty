-- The app no longer signs in to a platform, so nothing reads the saved access
-- token. It cannot be restored afterwards.
--
-- `secure_delete` overwrites what this statement frees, which `SQLite`
-- otherwise leaves readable in the file. It does not reach older copies that
-- earlier writes may have left in free space: only `VACUUM` clears those, and
-- it cannot run inside the migration's transaction.
PRAGMA secure_delete = ON;

DELETE FROM setting WHERE name = 'PlatformSignIn';

PRAGMA secure_delete = OFF;
