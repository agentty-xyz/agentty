-- The per-lens record that a finished review leaves behind, and the daily
-- record of the board lens that Sync makes itself. A record keeps the commits
-- the review read and the tasks of earlier findings still open as JSON, and
-- the board's reading for the board lens; the review task that made it is
-- null for the board. Each finding of a record keeps its severity, what came
-- of it, and the task that carries it. The migration only adds tables: no
-- existing row changes, and no event kind joins the check, since 007 already
-- holds `review_recorded`.

CREATE TABLE review_records (
    project_id BIGINT NOT NULL,
    id BIGINT NOT NULL,
    lens TEXT COLLATE "C" NOT NULL,
    task_number BIGINT,
    at_ms BIGINT NOT NULL,
    clean BOOLEAN NOT NULL,
    commits JSONB NOT NULL,
    still_open JSONB NOT NULL,
    board JSONB,
    CONSTRAINT review_records_pkey PRIMARY KEY (project_id, id),
    CONSTRAINT review_records_project FOREIGN KEY (project_id) REFERENCES projects (id),
    CONSTRAINT review_records_task FOREIGN KEY (project_id, task_number) REFERENCES tasks (project_id, number),
    CONSTRAINT review_records_lens CHECK (lens = ANY (ARRAY['board', 'security', 'structure', 'docs', 'design', 'delivery'])),
    CONSTRAINT review_records_id CHECK (id >= 1),
    CONSTRAINT review_records_at CHECK (at_ms >= 0),
    CONSTRAINT review_records_board CHECK ((lens = 'board') = (board IS NOT NULL) AND (lens = 'board') = (task_number IS NULL)),
    CONSTRAINT review_records_lists CHECK (jsonb_typeof(commits) = 'array' AND jsonb_typeof(still_open) = 'array')
);

-- Serves the latest records of a lens.
CREATE INDEX review_records_lens ON review_records (project_id, lens, id DESC);

CREATE TABLE review_findings (
    project_id BIGINT NOT NULL,
    record_id BIGINT NOT NULL,
    position BIGINT NOT NULL,
    severity TEXT COLLATE "C" NOT NULL,
    title TEXT NOT NULL,
    outcome TEXT COLLATE "C" NOT NULL,
    task_number BIGINT NOT NULL,
    CONSTRAINT review_findings_pkey PRIMARY KEY (project_id, record_id, position),
    CONSTRAINT review_findings_record FOREIGN KEY (project_id, record_id) REFERENCES review_records (project_id, id),
    CONSTRAINT review_findings_task FOREIGN KEY (project_id, task_number) REFERENCES tasks (project_id, number),
    CONSTRAINT review_findings_position CHECK (position >= 0),
    CONSTRAINT review_findings_severity CHECK (severity = ANY (ARRAY['high', 'medium', 'low'])),
    CONSTRAINT review_findings_outcome CHECK (outcome = ANY (ARRAY['filed', 'still_open', 'proposed'])),
    CONSTRAINT review_findings_title CHECK (char_length(title) BETWEEN 1 AND 200)
);

-- Serves the read of which tasks of a lens's findings are still open.
CREATE INDEX review_findings_task ON review_findings (project_id, task_number);
