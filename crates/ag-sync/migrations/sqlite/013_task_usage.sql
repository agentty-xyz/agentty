-- What the sources of a task report of the usage its work took: one row per
-- task, reporting account, and source, which the source's next report
-- replaces. A row names the task and never a claim. A figure or a field the
-- report leaves out is null, which reads as unknown and never as 0. The
-- migration only adds: no other row changes.

CREATE TABLE task_usage (
    project TEXT NOT NULL,
    task INTEGER NOT NULL,
    github_id INTEGER NOT NULL,
    source TEXT NOT NULL,
    github_login TEXT NOT NULL,
    label TEXT,
    input_tokens INTEGER,
    cached_input_tokens INTEGER,
    output_tokens INTEGER,
    active_seconds INTEGER,
    cpu_seconds INTEGER,
    memory_gb_seconds INTEGER,
    model TEXT,
    measured_by TEXT,
    basis TEXT,
    as_of_ms INTEGER,
    reported_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project, task, github_id, source),
    CHECK (
        COALESCE(input_tokens, cached_input_tokens, output_tokens, active_seconds, cpu_seconds, memory_gb_seconds) IS NOT NULL
    ),
    CHECK (cached_input_tokens <= input_tokens),
    CHECK (basis IN ('measured', 'estimated'))
) STRICT;
