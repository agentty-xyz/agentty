-- Deletes every idea, whatever its state, with its proposal and its planning
-- runs, and every event of an idea. Nothing reads them any more, and the
-- deletion cannot be undone: only a backup made before it holds them.
--
-- The milestones and tasks that an accepted idea created stay, and so does
-- every other event with its `seq`, so the log of a project that held ideas has
-- gaps. The next event counts on from the last one that stays, so it can take
-- the `seq` of a deleted event that came after it.

DELETE FROM event WHERE kind IN ('"idea_submitted"', '"idea_proposed"', '"idea_failed"', '"idea_accepted"', '"idea_rejected"');

DROP TABLE idea_run;

DROP TABLE idea;
