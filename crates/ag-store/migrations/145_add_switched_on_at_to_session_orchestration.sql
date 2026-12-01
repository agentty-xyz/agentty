-- When the session's orchestrator was last switched on, in Unix seconds:
-- `enabled_at` until the user switches it off and on again. A settlement is
-- recorded only when its execution finished at or after it, so what settled
-- while the orchestrator was off is never recorded, while work still running
-- when it is switched on is recorded as it settles. `enabled_at` stays when
-- the session first orchestrated.
ALTER TABLE session_orchestration ADD COLUMN switched_on_at INTEGER NOT NULL DEFAULT 0;
UPDATE session_orchestration SET switched_on_at = enabled_at WHERE switched_on_at = 0;
