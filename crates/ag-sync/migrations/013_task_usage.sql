-- What the sources of a task report of the usage its work took: one row per
-- task, reporting account, and source, which the source's next report
-- replaces. A row names the task and never a claim, so it outlives the claim
-- and the task's close. A figure or a field the report leaves out is null,
-- which reads as unknown and never as 0. The migration only adds: no other row
-- changes.

CREATE TABLE task_usage (
    project_id BIGINT NOT NULL,
    task_number BIGINT NOT NULL,
    github_id BIGINT NOT NULL,
    source TEXT COLLATE "C" NOT NULL,
    github_login TEXT NOT NULL,
    label TEXT COLLATE "C",
    input_tokens BIGINT,
    cached_input_tokens BIGINT,
    output_tokens BIGINT,
    active_seconds BIGINT,
    cpu_seconds BIGINT,
    memory_gb_seconds BIGINT,
    model TEXT COLLATE "C",
    measured_by TEXT COLLATE "C",
    basis TEXT COLLATE "C",
    as_of_ms BIGINT,
    reported_at_ms BIGINT NOT NULL,
    CONSTRAINT task_usage_pkey PRIMARY KEY (project_id, task_number, github_id, source),
    CONSTRAINT task_usage_task FOREIGN KEY (project_id, task_number) REFERENCES tasks (project_id, number),
    CONSTRAINT task_usage_github_id CHECK (github_id >= 0),
    CONSTRAINT task_usage_names CHECK (
        source ~ '^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$'
        AND label ~ '^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$'
        AND measured_by ~ '^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$'
        AND model ~ '^[A-Za-z0-9][][A-Za-z0-9._/:@-]{0,99}$'
    ),
    CONSTRAINT task_usage_some_figure CHECK (
        num_nonnulls(input_tokens, cached_input_tokens, output_tokens, active_seconds, cpu_seconds, memory_gb_seconds) > 0
    ),
    CONSTRAINT task_usage_tokens CHECK (
        input_tokens BETWEEN 0 AND 1000000000000
        AND cached_input_tokens BETWEEN 0 AND 1000000000000
        AND output_tokens BETWEEN 0 AND 1000000000000
        AND cached_input_tokens <= input_tokens
    ),
    CONSTRAINT task_usage_amounts CHECK (
        active_seconds BETWEEN 0 AND 1000000000
        AND cpu_seconds BETWEEN 0 AND 1000000000
        AND memory_gb_seconds BETWEEN 0 AND 1000000000
    ),
    CONSTRAINT task_usage_basis CHECK (basis = ANY (ARRAY['measured', 'estimated'])),
    CONSTRAINT task_usage_times CHECK (as_of_ms >= 0 AND reported_at_ms >= 0)
);
