-- A task's links, as "Tasks" in `docs/sync.md` describes: what its work is
-- recorded under while it is open, such as its branch, its pull request, or
-- a plan entry, each a target with an optional label.
--
-- A task has each target once. Its links are ordered by the `seq` of the
-- event that added each and, inside one event, by its `place` in the call,
-- so both stores answer the same latest link. Relabeling a link changes its
-- label only, so it keeps its place. The foreign key keeps every link in its
-- task's project. The events' check already admits `task_link_added` and
-- `task_link_removed`.
--
-- The migration only adds a table. An image older than this migration
-- refuses to start against a database that ran it.

CREATE TABLE task_links (
    project_id BIGINT NOT NULL,
    task_number BIGINT NOT NULL,
    target TEXT NOT NULL,
    label TEXT,
    seq BIGINT NOT NULL,
    place SMALLINT NOT NULL,
    CONSTRAINT task_links_pkey PRIMARY KEY (project_id, task_number, target),
    CONSTRAINT task_links_task FOREIGN KEY (project_id, task_number)
        REFERENCES tasks (project_id, number),
    CONSTRAINT task_links_seq CHECK (seq >= 1),
    CONSTRAINT task_links_place CHECK (place >= 0)
);
