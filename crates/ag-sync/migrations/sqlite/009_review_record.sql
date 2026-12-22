-- The records that finished reviews leave behind, and the daily record of the
-- board lens, in the order they were made, as JSON beside the lens. The
-- migration only adds: no other row changes.

CREATE TABLE review_record (
    project TEXT NOT NULL,
    position INTEGER NOT NULL,
    lens TEXT NOT NULL,
    record TEXT NOT NULL,
    PRIMARY KEY (project, position)
) STRICT;
