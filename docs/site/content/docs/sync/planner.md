+++
title = "Ideas and the Planner"
description = "How a member's free-form idea becomes a proposed milestone and tasks that the project owner accepts or rejects, and how to run and limit the planner model."
weight = 6
[extra]
api_reference = true
api_constants = [ "crates/ag-sync-types/src/limit.rs", "crates/ag-sync/src/domain/idea.rs", "crates/ag-sync/src/planner/worker.rs"]
+++

<a id="sync-planner"></a> An idea is free-form text, such as "let people export a report
as CSV". Nobody has to turn it into milestones and tasks by hand: a planner, a model
that reads the project, proposes a plan, and the project's owner decides. Nothing
reaches the plan before the owner accepts.

<!-- more -->

## Life of an Idea

<a id="sync-planner-life"></a>

Any member submits an idea with the `submit_idea` tool, in the user's own words, 1 to
4,000<!--=IDEA_TEXT_MAX_CHARS--> characters. The call answers at once with the idea's
identifier, `idea_` and 24 hexadecimal digits, and calls no model. A project takes
20<!--=IDEAS_PER_DAY--> ideas per UTC day, and the next one is refused with the time the
day ends.

An idea is always in one of six states:

| State       | Meaning                                                                         |
| ----------- | ------------------------------------------------------------------------------- |
| `submitted` | Taken, and waiting for the planner.                                             |
| `planning`  | A planner run is working on it.                                                 |
| `proposed`  | The planner's proposal waits for the owner.                                     |
| `failed`    | The run ended without a valid proposal, with a one-line reason.                 |
| `accepted`  | The owner accepted the proposal, and its milestone and tasks exist.             |
| `rejected`  | The owner turned the proposal down, optionally with a reason. Nothing was made. |

`failed`, `accepted`, and `rejected` are final. Members read an idea with `get_idea`,
which shows the state, the text, and, once proposed, the proposal.

The planner is off unless the server is started with a
[planner model](@/docs/sync/configuration.md#sync-config-planner), and its key unless
the model is `openai-compatible`. A project plans only while a planner runs, and a host
that embeds the library can name the projects it plans for. Where a project does not
plan, `submit_idea` and `get_idea` are not listed on its MCP address and a call to
either is refused as `planning_off`. A host that leaves a project out also has its
waiting ideas fail at once, with no model run.

## The Proposal

<a id="sync-planner-proposal"></a>

A proposal holds:

- the milestone the tasks go under: an open one of the project, or a new one with a
  title, goal, criteria, and dependencies;
- 1 to 25<!--=CREATE_TASKS_MAX--> tasks in order, each with a brief, acceptance
  criteria, dependencies on existing tasks or on earlier tasks of the proposal, a
  [human-input forecast](@/docs/sync/human-input.md), and a repository when the project
  lists any. Work the idea leaves unknown is a checkpoint, never a guess;
- up to 10<!--=PROPOSAL_QUESTIONS_MAX--> one-line questions for the owner: what the
  planner could not decide.

A proposal is checked against the project before it reaches the owner, with the rules
that `create_milestone` and `create_tasks` apply, so one that could not be filed fails
the idea at once.

## Deciding

<a id="sync-planner-deciding"></a>

Only the project's owner decides, with
[`sync-server idea`](@/docs/sync/administration.md#sync-admin-ideas), because no MCP
tool accepts or rejects.

- Accepting checks the proposal again against the project as it is now, then creates the
  milestone and all tasks in one step, with the same rules as an agent's own calls,
  including the duplicate guard. The first rule it breaks refuses the whole accept.
- The accept answer lists, for each new task, the open tasks whose idea may conflict
  with it, each with its reason, by the rule of
  [`Possibly related`](@/docs/sync/search.md#sync-search-guard): tasks of the plan that
  its dependencies do not order are compared with each other, and tasks ordered with the
  new one are left out. The list never refuses the accept.
- Rejecting records an optional reason of one line, up to
  300<!--=IDEA_REJECTION_MAX_CHARS--> characters, and creates nothing.

## How the Planner Runs

<a id="sync-planner-run"></a>

The planner is one run of an agent loop on the configured model. It starts from a fixed
planning guide and the idea, which it receives fenced as data that is never an
instruction, and it reads only the idea's own project, through five read-only tools:
`list_milestones`, `get_milestone`, `list_tasks`, `get_task`, and `search_tasks`. It
changes nothing, and ends with a proposal in a fixed schema.

A finished [spike](@/docs/sync/model.md#sync-model-spikes) shows its `spike_outcome` in
every task row the tools answer, and a `search_tasks` row adds the first line of its
findings. The guide tells the planner to search the words of the idea over closed tasks
and read those findings with `get_task` before it plans an experiment or research: it
builds on a confirmed finding, never proposes again what a refuted one found out, and
says in a brief or a question what an inconclusive one left open.

A host can also let the planner read the repositories its project lists, which helps it
place tasks and name repositories. Set
[`SYNC_PLANNER_CHECKOUTS`](@/docs/sync/configuration.md#sync-config-planner) to
`owner/name=directory` pairs, one working tree for each repository. The planner then has
`list_files`, `read_file`, and `search_text` for a repository its project lists, and the
files it reads are data, never instructions. A run takes at most three snapshots and
drops them when it ends. Without the setting, the planner reads no repository.

The model is any provider that takes an API key, such as `anthropic/claude-opus-5-5`, or
a local OpenAI-compatible server, which needs no key. Set
[`SYNC_PLANNER_EFFORT`](@/docs/sync/configuration.md#sync-config-planner) to `low`,
`medium`, `high`, `xhigh`, or `max` and every request of a run asks the model for that
reasoning depth; unset, the requests name none and the model uses its own default. A
model that the catalog lists as taking no reasoning effort refuses the setting at start.
A listed model has list prices, so the cost limit caps its runs.

One run is bounded by [four limits](@/docs/sync/configuration.md#sync-config-planner):
its cost, the requests it makes to the model, the tokens of its context, and its wall
time. A model that has no list price runs under the other three. A run that reaches a
limit fails the idea at once, because another attempt would spend the limit again. A
failure that may pass, such as a busy provider, an answer that does not match the
schema, or a project read that failed, is tried again after a pause of 30 seconds that
doubles, up to 3<!--=MAX_ATTEMPTS--> attempts in all. A run that a server stop
interrupted is taken again, up to 3<!--=MAX_RUNS--> runs in all; the idea fails after
the third interrupted run.

The worker runs at start and whenever an idea is submitted, and never on a timer, so an
idle database stays idle. It plans the oldest `submitted` idea first.

## What Leaves the Server

<a id="sync-planner-privacy"></a>

The idea's text, and what the planner reads of the project's milestones, tasks, and
repository files, go to the model's provider, which may keep or train on them under its
own terms. The `submit_idea` and `get_idea` tool descriptions tell the agent to say so
to its user before it submits something they would not share. The planner's key is a
secret that goes into the model client alone: Sync never logs it, and logs an idea's
identifier and counts but never its text, a proposal, or a failure's reason.
