-- Remote control is gone, so nothing reads what it stored. The paired devices
-- and the instance's private key cannot be restored afterwards.
--
-- `secure_delete` overwrites what these statements free, which `SQLite`
-- otherwise leaves readable in the file. It does not reach older copies that
-- earlier writes may have left in free space: only `VACUUM` clears those, and
-- it cannot run inside the migration's transaction.
PRAGMA secure_delete = ON;

DROP TABLE remote_device;

DELETE FROM setting WHERE name = 'RemoteInstanceKey';

-- Only remote control read `keep_on`. The value is empty while signed out;
-- one that is not JSON, or holds no `keep_on`, stays as it is. `CASE` keeps
-- the JSON functions away from a value they would fail on.
UPDATE setting
SET value = json_remove(value, '$.keep_on')
WHERE name = 'PlatformSignIn'
  AND CASE
      WHEN json_valid(value) THEN json_type(value, '$.keep_on') IS NOT NULL
      ELSE 0
  END;

PRAGMA secure_delete = OFF;
