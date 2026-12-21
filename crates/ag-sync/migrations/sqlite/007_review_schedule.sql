-- The review schedule of each lens a project keeps, in the order of the
-- lenses, as JSON beside the lens that keys it. The migration only adds: no
-- other row changes.

CREATE TABLE review_schedule (
    project TEXT NOT NULL,
    lens TEXT NOT NULL,
    position INTEGER NOT NULL,
    schedule TEXT NOT NULL,
    PRIMARY KEY (project, lens)
) STRICT;
