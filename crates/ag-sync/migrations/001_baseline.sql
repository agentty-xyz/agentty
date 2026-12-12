-- Sync's schema: every table, constraint, and index, as "Storage" in
-- `docs/sync.md` describes. Later changes are numbered files after this one;
-- none edits it.
--
-- Embeddings are pgvector `vector` values of no fixed length, so the extension
-- must be creatable: a deployed database has it enabled already, and creating
-- it there is a no-op.

CREATE EXTENSION IF NOT EXISTS vector;

-- A task's claims: who holds it, since when, and when the hold ended.
CREATE TABLE claims (
    id bigint GENERATED ALWAYS AS IDENTITY,
    task_number bigint NOT NULL,
    id_hash bytea NOT NULL,
    github_id bigint NOT NULL,
    github_login text NOT NULL,
    session text,
    claimed_at_ms bigint NOT NULL,
    last_activity_at_ms bigint NOT NULL,
    ended_at_ms bigint,
    project_id bigint NOT NULL,
    CONSTRAINT claims_claimed_at_ms_check CHECK ((claimed_at_ms >= 0)),
    CONSTRAINT claims_ended_at_ms_check CHECK ((ended_at_ms >= 0)),
    CONSTRAINT claims_github_id_check CHECK ((github_id >= 0)),
    CONSTRAINT claims_id_hash_check CHECK ((octet_length(id_hash) = 32)),
    CONSTRAINT claims_last_activity_at_ms_check CHECK ((last_activity_at_ms >= 0))
);

-- A project's append-only history; `seq` counts up within the project.
CREATE TABLE events (
    seq bigint NOT NULL,
    task_number bigint,
    kind text NOT NULL,
    actor text NOT NULL,
    session text,
    body text,
    at_ms bigint NOT NULL,
    project_id bigint NOT NULL,
    milestone_id bigint,
    CONSTRAINT events_at_ms_check CHECK ((at_ms >= 0)),
    CONSTRAINT events_kind_check CHECK ((kind = ANY (ARRAY['task_created'::text, 'task_claimed'::text, 'claim_taken_over'::text, 'note_added'::text, 'claim_released'::text, 'task_finished'::text, 'task_canceled'::text, 'milestone_created'::text, 'milestone_edited'::text, 'milestone_moved'::text, 'milestone_urgency_changed'::text, 'milestone_dependency_added'::text, 'milestone_dependency_removed'::text, 'milestone_done'::text, 'milestone_canceled'::text, 'milestone_reopened'::text, 'task_milestone_set'::text, 'task_milestone_cleared'::text, 'task_dependency_added'::text, 'task_dependency_removed'::text, 'task_blocked'::text, 'task_unblocked'::text, 'task_link_added'::text, 'task_link_removed'::text, 'task_kind_changed'::text, 'task_edited'::text, 'task_repository_set'::text, 'task_human_input_set'::text, 'human_input_recorded'::text, 'human_input_withdrawn'::text, 'project_repository_added'::text, 'project_repository_removed'::text, 'decision_set'::text, 'decision_revoked'::text, 'idea_submitted'::text, 'idea_proposed'::text, 'idea_failed'::text, 'idea_accepted'::text, 'idea_rejected'::text]))),
    CONSTRAINT events_names_something CHECK ((((task_number IS NULL) AND (milestone_id IS NULL)) = (kind = ANY (ARRAY['project_repository_added'::text, 'project_repository_removed'::text, 'decision_set'::text, 'decision_revoked'::text, 'idea_submitted'::text, 'idea_proposed'::text, 'idea_failed'::text, 'idea_accepted'::text, 'idea_rejected'::text])))),
    CONSTRAINT events_seq_check CHECK ((seq >= 1))
);

-- Ideas submitted for planning, each with the planner's proposal and its decision.
CREATE TABLE ideas (
    project_id bigint NOT NULL,
    id text NOT NULL COLLATE "C",
    submitter text NOT NULL,
    text text NOT NULL,
    state text NOT NULL COLLATE "C",
    failure text,
    proposal jsonb,
    submitted_at_ms bigint NOT NULL,
    updated_at_ms bigint NOT NULL,
    attempts integer DEFAULT 0 NOT NULL,
    CONSTRAINT ideas_attempts CHECK ((attempts >= 0)),
    CONSTRAINT ideas_failure CHECK (
CASE state
    WHEN 'failed'::text THEN ((failure IS NOT NULL) AND ((char_length(failure) >= 1) AND (char_length(failure) <= 300)))
    ELSE (failure IS NULL)
END),
    CONSTRAINT ideas_proposal CHECK (((state = ANY (ARRAY['proposed'::text, 'accepted'::text, 'rejected'::text])) = (proposal IS NOT NULL))),
    CONSTRAINT ideas_state CHECK ((state = ANY (ARRAY['submitted'::text, 'planning'::text, 'proposed'::text, 'failed'::text, 'accepted'::text, 'rejected'::text]))),
    CONSTRAINT ideas_text CHECK (((char_length(text) >= 1) AND (char_length(text) <= 4000))),
    CONSTRAINT ideas_times CHECK (((submitted_at_ms >= 0) AND (updated_at_ms >= submitted_at_ms)))
);

-- The milestones a milestone waits for.
CREATE TABLE milestone_dependencies (
    project_id bigint NOT NULL,
    milestone_id bigint NOT NULL,
    depends_on_id bigint NOT NULL,
    created_at_ms bigint NOT NULL,
    CONSTRAINT milestone_dependencies_created CHECK ((created_at_ms >= 0)),
    CONSTRAINT milestone_dependencies_not_itself CHECK ((milestone_id <> depends_on_id))
);

-- A project's milestones, in a total order by `position`.
CREATE TABLE milestones (
    id bigint GENERATED ALWAYS AS IDENTITY,
    project_id bigint NOT NULL,
    number bigint NOT NULL,
    title text NOT NULL,
    goal text NOT NULL,
    status text NOT NULL,
    created_by text NOT NULL,
    created_at_ms bigint NOT NULL,
    updated_at_ms bigint NOT NULL,
    closed_at_ms bigint,
    acceptance_criteria text[] DEFAULT '{}'::text[] NOT NULL,
    criteria_confirmed boolean DEFAULT false NOT NULL,
    "position" bigint NOT NULL,
    CONSTRAINT milestones_acceptance_criteria_max CHECK ((cardinality(acceptance_criteria) <= 10)),
    CONSTRAINT milestones_check CHECK (((status = 'open'::text) = (closed_at_ms IS NULL))),
    CONSTRAINT milestones_closed_at_ms_check CHECK ((closed_at_ms >= 0)),
    CONSTRAINT milestones_created_at_ms_check CHECK ((created_at_ms >= 0)),
    CONSTRAINT milestones_criteria_confirmed_done CHECK (((NOT criteria_confirmed) OR (status = 'done'::text))),
    CONSTRAINT milestones_number_check CHECK ((number >= 1)),
    CONSTRAINT milestones_position_positive CHECK (("position" >= 1)),
    CONSTRAINT milestones_status_check CHECK ((status = ANY (ARRAY['open'::text, 'done'::text, 'canceled'::text]))),
    CONSTRAINT milestones_updated_at_ms_check CHECK ((updated_at_ms >= 0))
);

-- Open invitations to join a project, one per invited account.
CREATE TABLE project_invitations (
    id text NOT NULL COLLATE "C",
    project_id bigint NOT NULL,
    github_id bigint NOT NULL,
    invited_by bigint NOT NULL,
    invited_at_ms bigint NOT NULL,
    expires_at_ms bigint NOT NULL,
    CONSTRAINT project_invitations_expiry CHECK ((expires_at_ms > invited_at_ms)),
    CONSTRAINT project_invitations_github_id CHECK ((github_id >= 0)),
    CONSTRAINT project_invitations_id CHECK ((id ~ '^inv_[0-9a-f]{24}$'::text)),
    CONSTRAINT project_invitations_invited_at CHECK ((invited_at_ms >= 0)),
    CONSTRAINT project_invitations_invited_by CHECK ((invited_by >= 0))
);

-- The accounts that reach a project; exactly one is its `owner`.
CREATE TABLE project_members (
    project_id bigint NOT NULL,
    github_id bigint NOT NULL,
    role text NOT NULL,
    added_by bigint NOT NULL,
    added_at_ms bigint NOT NULL,
    CONSTRAINT project_members_added_at CHECK ((added_at_ms >= 0)),
    CONSTRAINT project_members_added_by CHECK ((added_by >= 0)),
    CONSTRAINT project_members_github_id CHECK ((github_id >= 0)),
    CONSTRAINT project_members_role CHECK ((role = ANY (ARRAY['owner'::text, 'member'::text])))
);

-- A project, named by `key`, which is unique across all projects.
CREATE TABLE projects (
    key text NOT NULL COLLATE "C",
    name text NOT NULL,
    created_at_ms bigint NOT NULL,
    next_task_number bigint DEFAULT 1 NOT NULL,
    next_event_seq bigint DEFAULT 1 NOT NULL,
    id bigint GENERATED ALWAYS AS IDENTITY,
    owner_github_id bigint NOT NULL,
    next_milestone_number bigint DEFAULT 1 NOT NULL,
    repositories text[] DEFAULT '{}'::text[] NOT NULL,
    CONSTRAINT projects_created_at_ms_check CHECK ((created_at_ms >= 0)),
    CONSTRAINT projects_next_event_seq_check CHECK ((next_event_seq >= 1)),
    CONSTRAINT projects_next_milestone_number_check CHECK ((next_milestone_number >= 1)),
    CONSTRAINT projects_next_task_number_check CHECK ((next_task_number >= 1)),
    CONSTRAINT projects_owner_github_id_check CHECK ((owner_github_id >= 0)),
    CONSTRAINT projects_repositories_max CHECK ((cardinality(repositories) <= 20))
);

-- The notice a task's open question needs, and how its delivery went.
CREATE TABLE question_notices (
    project_id bigint NOT NULL,
    task_number bigint NOT NULL,
    set_at_ms bigint NOT NULL,
    status text NOT NULL COLLATE "C",
    outcome text COLLATE "C",
    attempts bigint NOT NULL,
    due_at_ms bigint NOT NULL,
    created_at_ms bigint NOT NULL,
    updated_at_ms bigint NOT NULL,
    CONSTRAINT question_notices_attempts CHECK ((attempts >= 0)),
    CONSTRAINT question_notices_outcome CHECK (COALESCE(
CASE status
    WHEN 'sent'::text THEN (outcome = 'sent'::text)
    WHEN 'skipped'::text THEN (outcome = ANY (ARRAY['no_address'::text, 'opted_out'::text, 'not_eligible'::text, 'unconfigured'::text]))
    ELSE (outcome IS NULL)
END, false)),
    CONSTRAINT question_notices_status CHECK ((status = ANY (ARRAY['pending'::text, 'sent'::text, 'skipped'::text, 'obsolete'::text, 'failed'::text]))),
    CONSTRAINT question_notices_times CHECK (((set_at_ms >= 0) AND (due_at_ms >= 0) AND (created_at_ms >= 0) AND (updated_at_ms >= created_at_ms)))
);

-- A project's standing decision on each topic a person otherwise always answers.
CREATE TABLE standing_decisions (
    project_id bigint NOT NULL,
    topic text NOT NULL COLLATE "C",
    text text NOT NULL,
    set_by text NOT NULL,
    set_at_ms bigint NOT NULL,
    CONSTRAINT standing_decisions_set_at CHECK ((set_at_ms >= 0)),
    CONSTRAINT standing_decisions_text CHECK (((char_length(text) >= 1) AND (char_length(text) <= 2000))),
    CONSTRAINT standing_decisions_topic CHECK ((topic = ANY (ARRAY['merge'::text, 'takeover'::text, 'dependency_bump'::text, 'data_deletion'::text, 'spending'::text, 'release'::text, 'public_api_break'::text])))
);

-- The tasks a task waits for.
CREATE TABLE task_dependencies (
    project_id bigint NOT NULL,
    task_number bigint NOT NULL,
    depends_on bigint NOT NULL,
    created_at_ms bigint NOT NULL,
    CONSTRAINT task_dependencies_created CHECK ((created_at_ms >= 0)),
    CONSTRAINT task_dependencies_not_itself CHECK ((task_number <> depends_on))
);

-- The links a task carries, such as its pull request.
CREATE TABLE task_links (
    project_id bigint NOT NULL,
    task_number bigint NOT NULL,
    target text NOT NULL,
    label text,
    seq bigint NOT NULL,
    place smallint NOT NULL,
    CONSTRAINT task_links_place CHECK ((place >= 0)),
    CONSTRAINT task_links_seq CHECK ((seq >= 1))
);

-- A project's tasks, each under one milestone of its own project.
CREATE TABLE tasks (
    number bigint NOT NULL,
    title text NOT NULL,
    brief text NOT NULL,
    status text NOT NULL,
    summary text,
    result_url text,
    created_by text NOT NULL,
    created_at_ms bigint NOT NULL,
    updated_at_ms bigint NOT NULL,
    closed_at_ms bigint,
    project_id bigint NOT NULL,
    milestone_id bigint NOT NULL,
    follows_up bigint,
    kind text DEFAULT 'task'::text NOT NULL,
    found_in_target text,
    found_in_label text,
    blocked_reason text,
    blocked_at_ms bigint,
    repository text,
    embedding vector,
    embedding_model text,
    acceptance_criteria text[] DEFAULT '{}'::text[] NOT NULL,
    criteria_confirmed boolean DEFAULT false NOT NULL,
    human_input_level text,
    human_input_kind text,
    human_input_when text,
    human_input_what text,
    human_input_set_at_ms bigint,
    human_input_text text,
    human_input_by text,
    human_input_at_ms bigint,
    human_input_topic text,
    created_by_github_id bigint,
    human_input_decision text,
    CONSTRAINT tasks_acceptance_criteria_max CHECK ((cardinality(acceptance_criteria) <= 10)),
    CONSTRAINT tasks_blocked_at CHECK ((blocked_at_ms >= 0)),
    CONSTRAINT tasks_blocked_both CHECK (((blocked_reason IS NULL) = (blocked_at_ms IS NULL))),
    CONSTRAINT tasks_blocked_open CHECK (((status = 'open'::text) OR (blocked_reason IS NULL))),
    CONSTRAINT tasks_check CHECK (((status = 'open'::text) = (closed_at_ms IS NULL))),
    CONSTRAINT tasks_closed_at_ms_check CHECK ((closed_at_ms >= 0)),
    CONSTRAINT tasks_created_at_ms_check CHECK ((created_at_ms >= 0)),
    CONSTRAINT tasks_created_by_github_id CHECK ((created_by_github_id >= 0)),
    CONSTRAINT tasks_criteria_confirmed_done CHECK (((NOT criteria_confirmed) OR (status = 'done'::text))),
    CONSTRAINT tasks_embedding_model CHECK (((embedding IS NULL) = (embedding_model IS NULL))),
    CONSTRAINT tasks_follows_up_earlier CHECK ((follows_up < number)),
    CONSTRAINT tasks_found_in_bug CHECK (((found_in_target IS NULL) OR (kind = 'bug'::text))),
    CONSTRAINT tasks_found_in_label CHECK (((found_in_label IS NULL) OR (found_in_target IS NOT NULL))),
    CONSTRAINT tasks_human_input_decision CHECK (((human_input_decision IS NULL) OR ((human_input_text IS NOT NULL) AND (human_input_decision = ANY (ARRAY['merge'::text, 'takeover'::text, 'dependency_bump'::text]))))),
    CONSTRAINT tasks_human_input_recorded CHECK ((((human_input_text IS NULL) = (human_input_by IS NULL)) AND ((human_input_text IS NULL) = (human_input_at_ms IS NULL)) AND ((human_input_text IS NULL) OR (human_input_level IS NOT NULL)) AND ((human_input_text IS NULL) OR (char_length(human_input_text) BETWEEN 1 AND 2000 AND human_input_at_ms >= 0)))),
    CONSTRAINT tasks_human_input_shape CHECK (COALESCE(
CASE
    WHEN (human_input_level IS NULL) THEN ((human_input_kind IS NULL) AND (human_input_when IS NULL) AND (human_input_what IS NULL) AND (human_input_set_at_ms IS NULL))
    WHEN (human_input_level = 'none'::text) THEN ((human_input_kind IS NULL) AND (human_input_when IS NULL) AND (human_input_what IS NULL) AND (human_input_set_at_ms >= 0))
    WHEN (human_input_level = ANY (ARRAY['likely'::text, 'certain'::text])) THEN ((human_input_kind = ANY (ARRAY['decision'::text, 'access'::text, 'manual_action'::text, 'approval'::text])) AND (human_input_when = ANY (ARRAY['before_start'::text, 'mid_work'::text, 'at_landing'::text])) AND ((char_length(human_input_what) >= 1) AND (char_length(human_input_what) <= 200)) AND (human_input_set_at_ms >= 0))
    WHEN (human_input_level = 'required'::text) THEN ((human_input_kind = ANY (ARRAY['decision'::text, 'access'::text, 'manual_action'::text, 'approval'::text])) AND (human_input_when = ANY (ARRAY['before_start'::text, 'at_landing'::text])) AND ((char_length(human_input_what) >= 1) AND (char_length(human_input_what) <= 200)) AND (human_input_set_at_ms >= 0))
    ELSE false
END, false)),
    CONSTRAINT tasks_human_input_topic CHECK (((human_input_topic IS NULL) OR (COALESCE((human_input_level = ANY (ARRAY['likely'::text, 'certain'::text, 'required'::text])), false) AND (human_input_topic = ANY (ARRAY['merge'::text, 'takeover'::text, 'dependency_bump'::text, 'data_deletion'::text, 'spending'::text, 'release'::text, 'public_api_break'::text]))))),
    CONSTRAINT tasks_kind CHECK ((kind = ANY (ARRAY['task'::text, 'bug'::text, 'checkpoint'::text]))),
    CONSTRAINT tasks_number_check CHECK ((number >= 1)),
    CONSTRAINT tasks_status_check CHECK ((status = ANY (ARRAY['open'::text, 'done'::text, 'canceled'::text]))),
    CONSTRAINT tasks_updated_at_ms_check CHECK ((updated_at_ms >= 0))
);

-- Access tokens, stored as hashes; an ephemeral one names its project and expires.
CREATE TABLE tokens (
    hash bytea NOT NULL,
    id text NOT NULL COLLATE "C",
    github_id bigint NOT NULL,
    github_login text NOT NULL,
    name text NOT NULL,
    created_at_ms bigint NOT NULL,
    last_used_at_ms bigint,
    project_key text COLLATE "C",
    expires_at_ms bigint,
    CONSTRAINT tokens_created_at_ms_check CHECK ((created_at_ms >= 0)),
    CONSTRAINT tokens_ephemeral_pair CHECK (((project_key IS NULL) = (expires_at_ms IS NULL))),
    CONSTRAINT tokens_expires_at_ms_check CHECK (((expires_at_ms IS NULL) OR (expires_at_ms >= 0))),
    CONSTRAINT tokens_github_id_check CHECK ((github_id >= 0)),
    CONSTRAINT tokens_hash_check CHECK ((octet_length(hash) = 32)),
    CONSTRAINT tokens_last_used_at_ms_check CHECK ((last_used_at_ms >= 0))
);

ALTER TABLE claims
    ADD CONSTRAINT claims_pkey PRIMARY KEY (id);

ALTER TABLE events
    ADD CONSTRAINT events_pkey PRIMARY KEY (project_id, seq);

ALTER TABLE ideas
    ADD CONSTRAINT ideas_pkey PRIMARY KEY (project_id, id);

ALTER TABLE milestone_dependencies
    ADD CONSTRAINT milestone_dependencies_pkey PRIMARY KEY (milestone_id, depends_on_id);

ALTER TABLE milestones
    ADD CONSTRAINT milestones_pkey PRIMARY KEY (id);

ALTER TABLE milestones
    ADD CONSTRAINT milestones_project_id UNIQUE (project_id, id);

ALTER TABLE milestones
    ADD CONSTRAINT milestones_project_number UNIQUE (project_id, number);

ALTER TABLE milestones
    ADD CONSTRAINT milestones_project_position_key UNIQUE (project_id, "position") DEFERRABLE INITIALLY DEFERRED;

ALTER TABLE project_invitations
    ADD CONSTRAINT project_invitations_one_per_account UNIQUE (project_id, github_id);

ALTER TABLE project_invitations
    ADD CONSTRAINT project_invitations_pkey PRIMARY KEY (id);

ALTER TABLE project_members
    ADD CONSTRAINT project_members_pkey PRIMARY KEY (project_id, github_id);

ALTER TABLE projects
    ADD CONSTRAINT projects_key UNIQUE (key);

ALTER TABLE projects
    ADD CONSTRAINT projects_pkey PRIMARY KEY (id);

ALTER TABLE question_notices
    ADD CONSTRAINT question_notices_pkey PRIMARY KEY (project_id, task_number, set_at_ms);

ALTER TABLE standing_decisions
    ADD CONSTRAINT standing_decisions_pkey PRIMARY KEY (project_id, topic);

ALTER TABLE task_dependencies
    ADD CONSTRAINT task_dependencies_pkey PRIMARY KEY (project_id, task_number, depends_on);

ALTER TABLE task_links
    ADD CONSTRAINT task_links_pkey PRIMARY KEY (project_id, task_number, target);

ALTER TABLE tasks
    ADD CONSTRAINT tasks_pkey PRIMARY KEY (project_id, number);

ALTER TABLE tokens
    ADD CONSTRAINT tokens_github_id_id_key UNIQUE (github_id, id);

ALTER TABLE tokens
    ADD CONSTRAINT tokens_pkey PRIMARY KEY (hash);

CREATE UNIQUE INDEX claims_one_live_per_task ON claims USING btree (project_id, task_number) WHERE (ended_at_ms IS NULL);

CREATE INDEX events_by_milestone ON events USING btree (milestone_id, seq) WHERE (milestone_id IS NOT NULL);

CREATE INDEX events_by_task ON events USING btree (project_id, task_number, seq);

CREATE INDEX ideas_by_day ON ideas USING btree (project_id, submitted_at_ms);

CREATE INDEX ideas_running ON ideas USING btree (updated_at_ms) WHERE (state = 'planning'::text);

CREATE INDEX ideas_waiting ON ideas USING btree (submitted_at_ms) WHERE (state = 'submitted'::text);

CREATE INDEX milestone_dependents ON milestone_dependencies USING btree (depends_on_id, milestone_id);

CREATE INDEX project_invitations_by_account ON project_invitations USING btree (github_id);

CREATE INDEX project_members_by_account ON project_members USING btree (github_id, project_id);

CREATE UNIQUE INDEX project_members_one_owner ON project_members USING btree (project_id) WHERE (role = 'owner'::text);

CREATE INDEX question_notices_due ON question_notices USING btree (due_at_ms) WHERE (status = 'pending'::text);

CREATE INDEX task_dependents ON task_dependencies USING btree (project_id, depends_on, task_number);

CREATE INDEX tasks_blocked ON tasks USING btree (project_id, blocked_at_ms, number) WHERE ((status = 'open'::text) AND (blocked_at_ms IS NOT NULL));

CREATE INDEX tasks_by_milestone ON tasks USING btree (milestone_id, number);

CREATE INDEX tasks_closed_by_milestone ON tasks USING btree (project_id, milestone_id, status) WHERE (status <> 'open'::text);

CREATE INDEX tasks_closed_latest ON tasks USING btree (project_id, closed_at_ms DESC, number DESC) WHERE (status <> 'open'::text);

CREATE INDEX tasks_follow_ups ON tasks USING btree (project_id, follows_up, number) WHERE (follows_up IS NOT NULL);

CREATE INDEX tasks_open ON tasks USING btree (project_id, number) WHERE (status = 'open'::text);

CREATE INDEX tasks_open_bugs ON tasks USING btree (project_id) WHERE ((status = 'open'::text) AND (kind = 'bug'::text));

CREATE INDEX tasks_owner_queue ON tasks USING btree (project_id, number) WHERE ((status = 'open'::text) AND (human_input_level = ANY (ARRAY['likely'::text, 'certain'::text, 'required'::text])) AND (human_input_text IS NULL));

CREATE INDEX tokens_expires_at_idx ON tokens USING btree (expires_at_ms) WHERE (expires_at_ms IS NOT NULL);

ALTER TABLE claims
    ADD CONSTRAINT claims_project_id_task_number_fkey FOREIGN KEY (project_id, task_number) REFERENCES tasks(project_id, number);

ALTER TABLE events
    ADD CONSTRAINT events_milestone_in_project FOREIGN KEY (project_id, milestone_id) REFERENCES milestones(project_id, id);

ALTER TABLE events
    ADD CONSTRAINT events_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id);

ALTER TABLE events
    ADD CONSTRAINT events_project_id_task_number_fkey FOREIGN KEY (project_id, task_number) REFERENCES tasks(project_id, number);

ALTER TABLE ideas
    ADD CONSTRAINT ideas_project FOREIGN KEY (project_id) REFERENCES projects(id);

ALTER TABLE milestone_dependencies
    ADD CONSTRAINT milestone_dependencies_milestone FOREIGN KEY (project_id, milestone_id) REFERENCES milestones(project_id, id);

ALTER TABLE milestone_dependencies
    ADD CONSTRAINT milestone_dependencies_target FOREIGN KEY (project_id, depends_on_id) REFERENCES milestones(project_id, id);

ALTER TABLE milestones
    ADD CONSTRAINT milestones_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id);

ALTER TABLE project_invitations
    ADD CONSTRAINT project_invitations_project FOREIGN KEY (project_id) REFERENCES projects(id);

ALTER TABLE project_members
    ADD CONSTRAINT project_members_project FOREIGN KEY (project_id) REFERENCES projects(id);

ALTER TABLE question_notices
    ADD CONSTRAINT question_notices_task FOREIGN KEY (project_id, task_number) REFERENCES tasks(project_id, number);

ALTER TABLE standing_decisions
    ADD CONSTRAINT standing_decisions_project FOREIGN KEY (project_id) REFERENCES projects(id);

ALTER TABLE task_dependencies
    ADD CONSTRAINT task_dependencies_target FOREIGN KEY (project_id, depends_on) REFERENCES tasks(project_id, number);

ALTER TABLE task_dependencies
    ADD CONSTRAINT task_dependencies_task FOREIGN KEY (project_id, task_number) REFERENCES tasks(project_id, number);

ALTER TABLE task_links
    ADD CONSTRAINT task_links_task FOREIGN KEY (project_id, task_number) REFERENCES tasks(project_id, number);

ALTER TABLE tasks
    ADD CONSTRAINT tasks_follows_up_task FOREIGN KEY (project_id, follows_up) REFERENCES tasks(project_id, number);

ALTER TABLE tasks
    ADD CONSTRAINT tasks_milestone_in_project FOREIGN KEY (project_id, milestone_id) REFERENCES milestones(project_id, id);

ALTER TABLE tasks
    ADD CONSTRAINT tasks_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id);
