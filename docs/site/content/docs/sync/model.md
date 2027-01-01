+++
title = "Projects, Milestones, and Tasks"
description = "The model Sync keeps: projects, members, repositories, milestones, tasks, checkpoints, claims, and the event log, with the rules that apply to each."
weight = 2
[extra]
api_reference = true
api_constants = [ "crates/ag-sync-types/src/limit.rs", "crates/ag-sync/src/domain/token.rs"]
+++

<a id="sync-model"></a> Sync keeps one record per project. This page defines what the
record holds and the rules every store applies the same way. Limits count Unicode
characters after Sync cleans a value, as [Text](#sync-model-text) describes, and a value
outside its limit is refused with a message that names the field.

<!-- more -->

## Projects and Members

<a id="sync-model-projects"></a>

A project has:

- a `key` that identifies it in addresses: 1 to 63<!--=PROJECT_KEY_MAX_CHARS-->
  characters of `a-z`, `0-9`, `.`, `_`, and `-`, starting with a letter or digit. It
  never changes, and no two projects share one.
- a `name`, the label people see, up to 100<!--=PROJECT_NAME_MAX_CHARS--> characters.
- the [repositories](#sync-model-repositories) its work is done in.
- an owner and up to 20<!--=PROJECT_MEMBERS_MAX--> members, the owner included.
- the account that created it, which stays the same when the owner hands the project to
  another member.
- `agents_decide`, whether an agent may [decide](#sync-model-decisions) a question of
  its task instead of asking a person. It is on for every project until the owner turns
  it off.

Creating a project also files its first milestone, `Sync onboarding`, with one open task
for each listed repository (one task when the project lists none). Each task asks to add
a "Work tracking" section to the repository's agent instructions, which the
`setup_repository` [prompt](@/docs/sync/mcp.md#sync-mcp-prompts) does.

A program that embeds Sync, or the
[operator of a server](@/docs/sync/administration.md#sync-admin-agent-projects), can let
an agent create projects for its account with the
[`create_project`](@/docs/sync/mcp.md#sync-mcp-tools) tool, within two limits: the
account owns fewer than 10<!--=AGENT_PROJECTS_OWNED_MAX--> projects and created fewer
than 3<!--=AGENT_PROJECTS_PER_DAY--> that UTC day. Every project the account created
that day counts, however it was created and whoever owns it now. These limits apply only
to creation by an agent: an operator creates projects without them.

The members are the people whose agents use the project. Every member does all of the
project's work: tasks, claims, notes, links, dependencies, and milestones, closing and
canceling them included. Only the owner changes the project's repositories and its
`agents_decide`, sets its
[standing decisions](@/docs/sync/human-input.md#sync-human-input-decisions), and removes
another account's [usage report](#sync-model-usage). Every read and write finds a
project through the caller's membership, so a project the caller is not a member of does
not exist for it and answers `404`. Removing a member releases every claim it holds,
turns each [wait on it](#sync-model-blocks) into an `outside` wait, and leaves its
tasks, notes, events, and usage reports as they were.

The server has no web pages and no invitations: the operator creates projects and adds
members with [`sync-server project`](@/docs/sync/administration.md#sync-admin-projects).

## Repositories

<a id="sync-model-repositories"></a>

A project lists the GitHub repositories its work is done in, up to
20<!--=PROJECT_REPOSITORIES_MAX--> of them, and each task names the one its work is done
in. A repository is `owner/name` as GitHub spells it, and two names are the same when
they are equal without regard to ASCII case. Sync only shows them and never contacts
GitHub.

The owner adds and removes repositories. A change is applied whole or refused whole, and
removals apply first. A repository that an open task names is never removed: the refusal
names the first tasks that use it, so they can be moved first. A task created while the
project lists repositories must name one of them; a project that lists none leaves tasks
without one.

## Milestones

<a id="sync-model-milestones"></a>

A milestone is a goal of the project that tasks serve, so an agent can tell what its
work is for and where a new task belongs. It is named `M3`, by a number that counts from
1 inside the project.

- A `title` of up to 200<!--=MILESTONE_TITLE_MAX_CHARS--> characters and a `goal` of up
  to 4,000<!--=MILESTONE_GOAL_MAX_CHARS--> characters say what it achieves and what done
  means.
- Up to 10<!--=ACCEPTANCE_CRITERIA_MAX--> `acceptance_criteria`, each one line of up to
  200<!--=ACCEPTANCE_CRITERION_MAX_CHARS--> characters. Closing a milestone as `done`
  confirms every criterion by number with `criteria_met`.
- A `position` that orders the open milestones. A milestone is created last, or
  immediately before or after another open milestone, and `move_milestone` moves it. The
  tools tell an agent to move one only when the owner states the order. Tasks ready to
  take follow [this order](#sync-model-milestone-order).
- Up to 20<!--=DEPENDENCIES_MAX--> dependencies on other milestones: "M4 depends on M2"
  means M4's work cannot land until M2 is done. A dependency never closes a cycle. While
  a milestone it depends on is open, a milestone's unclaimed tasks read as waiting
  rather than ready.
- A status, `open`, `done`, or `canceled`. Closing a milestone leaves its tasks as they
  are, and reopening it makes it take new tasks again. Only an open milestone takes a
  new task or changes its title, goal, criteria, position, or dependencies.
- When the last open task under a milestone finishes or is canceled, Sync settles the
  milestone in the same step. It closes as `canceled` when all of its tasks were
  canceled, and as `done` when it has no criteria. One with criteria stays open, and
  Sync files a [closing check](#sync-model-closing-checks) under it. The answer of
  `finish_task` or `cancel_task` says which of these happened.
- The `milestone_done` or `milestone_canceled` event of such a close carries the body
  `Closed automatically: its last open task closed.` Each one queues one notice for the
  project's owner through the host's notifier, which a host without one never sends and
  which the host delivers with its own settings and retries; a milestone reopened before
  the notice goes out ends it without a call, and a later close sends its own.
- A milestone with no task never closes on its own, nor does one that an enabled
  [review schedule](@/docs/sync/reviews.md#sync-reviews-home) names as its home.
  `close_milestone` closes any open one by hand, and `reopen_milestone` opens one again
  for a follow-up.

### Closing Checks

<a id="sync-model-closing-checks"></a>

A closing check is the last task of a milestone with criteria: whoever takes it compares
each criterion with what landed. Sync files it, so a plan needs no closing task.

- It is a `task` with the milestone's criteria as its own, no repository, and the
  project's owner as its creator. Its `task_created` event carries the session label
  `closing check`, by which Sync recognizes it: no caller may take that label, and a
  check moved to another milestone is an ordinary task there. When a criterion names a
  person's confirmation or approval, its forecast is a `required` `approval` due
  `at_landing`, so no agent decides it and the check finishes only after a person
  answered.
- Finishing it with `criteria_met` closes the milestone as `done`, its criteria
  confirmed.
- For a gap, its holder files the missing tasks under the milestone, makes the check
  depend on them with `edit_task_dependencies`, and releases it. The check is ready
  again once they close, and Sync files no second one meanwhile.
- A check that is canceled, that finishes unconfirmed, or whose criteria are not the
  milestone's leaves the milestone open, and Sync files nothing: the owner decides, with
  `close_milestone` or with new work.
- Work that closes later, after such a check or after a reopen, gets a new check once it
  leaves the milestone no open task.

### Milestones Without an Open Task

<a id="sync-model-empty-milestones"></a>

An open milestone can also end up with no open task while none closes: the last one
moves to another milestone, or the review schedule that kept it open is disabled.
`project_context` [lists](@/docs/sync/mcp.md#sync-mcp-empty-milestones) every open
milestone without an open task, except the home of an enabled
[review schedule](@/docs/sync/reviews.md#sync-reviews-home), which waits for its next
review. Sync gives each the first of these reasons that applies:

| Why it is open                                                                | What settles it                                                                    |
| ----------------------------------------------------------------------------- | ---------------------------------------------------------------------------------- |
| it has no task                                                                | its first task, or canceling it                                                    |
| it was reopened, and no task under it closed since                            | the follow-up it was reopened for, or closing it again                             |
| the latest of its tasks to close is its closing check, which did not close it | the user's decision, after comparing its goal and criteria with what landed        |
| all of its tasks were canceled                                                | canceling it, or a task for what is still wanted                                   |
| it has no criteria                                                            | the user's decision, after comparing its goal with what landed                     |
| none of these: it has criteria, and at least one of its tasks is done         | the [closing check](#sync-model-closing-checks) that Sync files under it by itself |

Sync files that check, the same task as when a last task closes, once the milestone was
quiet for 24<!--=CLOSING_CHECK_QUIET_HOURS--> hours: no event named it or a task under
it, and no task moved out of it. A schedule that moves to another home names only the
new one, so the hours of the old home do not start again. A canceled check that moves to
another milestone no longer counts here, so the milestone it left can get a new one. A
background worker does this in every host, with no setting, and two processes on one
database file one check. It never closes a milestone.

### Order and Started Milestones

<a id="sync-model-milestone-order"></a>

A milestone that others wait on is as urgent as the most urgent of them: its effective
position is the lowest `position` among its own and those of the open milestones that
depend on it, directly or through others. The tasks ready to take, in `project_context`
and for a worker's report, are sorted by:

1. the effective position of their milestone;
1. the milestone's own `position`, which orders the milestones that block the same one;
1. the task that starts the longest chain, then how many tasks wait on each, then the
   task's number.

A milestone is started once one of its tasks was claimed for the first time. Any number
of milestones may be open and started, and Sync refuses nothing because of it. The
[answers](@/docs/sync/mcp.md#sync-mcp-started) that start one more only remind the agent
of the others.

## Tasks

<a id="sync-model-tasks"></a>

A task is the unit of work: one pull request, or the commits of one change. Work that
needs several pull requests is one task each. Tasks are numbered from 1 inside the
project and named `#12`.

- A `title` of up to 200<!--=TITLE_MAX_CHARS--> characters and a `brief` of up to
  4,000<!--=BRIEF_MAX_CHARS--> characters. The brief holds the goal, what done means,
  and the decisions made so far.
- Up to 10<!--=ACCEPTANCE_CRITERIA_MAX--> `acceptance_criteria`, kept apart from the
  brief: what must be true for the task to count as done. Over MCP a task or a bug needs
  at least one, and a checkpoint or a research task has none.
- A `milestone`, which must be open when the task is filed under it. A task stays under
  its milestone when the milestone closes, and can move to another open one.
- A `repository`, as above, and a `kind`: `task` for ordinary work, `bug` for the fix of
  a defect found in merged code, in CI, or by a user (it may name where it was found),
  `checkpoint`, described [below](#sync-model-checkpoints), or `research`, described
  [below](#sync-model-research). Sync alone files the fifth kind, a `review`, when a
  [lens is due](@/docs/sync/reviews.md#sync-reviews-filing).
- Up to 5<!--=LINKS_MAX--> links, each a `target` of up to
  500<!--=LINK_TARGET_MAX_CHARS--> characters (a pull request, a branch, a plan entry)
  with an optional label. A task links at most one pull request, whose address Sync
  recognizes as GitHub, GitLab, or Bitbucket spells it. A host can have Sync finish the
  task when that pull request [merges](#sync-model-pull-requests).
- A `human_input` forecast, described in [Human Input](@/docs/sync/human-input.md),
  which also says
  [which questions only a person answers](@/docs/sync/human-input.md#sync-human-input-person-only).

A task is created behind the [duplicate guard](@/docs/sync/search.md#sync-search-guard),
and a task that follows up another names it with `follows_up`.

### States

<a id="sync-model-states"></a>

A task is stored as `open`, `done`, or `canceled`. What a reader sees also depends on
its claim:

| State         | Meaning                                                                                                                  |
| ------------- | ------------------------------------------------------------------------------------------------------------------------ |
| `unclaimed`   | open, and no session holds it                                                                                            |
| `in_progress` | open, and a session holds it                                                                                             |
| `stale`       | open, held, without activity for longer than the threshold, and not marked [held until a later date](#sync-model-claims) |
| `done`        | finished, with a summary and optionally a result URL                                                                     |
| `canceled`    | abandoned on purpose, with the reason kept in the same summary                                                           |

A `done` or `canceled` task is final: nothing reopens, claims, or changes it, apart from
its title and its milestone. When its work proves incomplete or wrong, a new task
follows it up, as [Landing a Change](#sync-model-landing) says of a failure after the
merge. The threshold for `stale` is [`--stale-after`](@/docs/sync/configuration.md),
four hours by default.

### Dependencies

<a id="sync-model-dependencies"></a>

A task depends on up to 20<!--=DEPENDENCIES_MAX--> tasks of its project: the tasks that
must be done before it can land. A task depends on another only when its idea needs what
the other adds, such as a model, a rule, or an interface, or conflicts with it because
both decide the same behavior differently; the dependency orders them so the later one
builds on the earlier. Touching the same files is never a reason, since a rebase settles
that, and tasks that do not depend on one another may run in parallel. Before filing a
task, check the open tasks, including those `Possibly related` lists, for an idea that
conflicts with it, and depend on that task or reconcile the two.

A dependency on a done task is met, one on an open task is unmet, and one on a canceled
task is broken until someone removes it. A change of dependencies is applied whole or
refused whole, and one that would close a cycle is refused.

Dependencies order landing, not claiming, and never refuse: a task can be claimed and
finished whatever it waits on, so a stacked change can start before the one below it
lands. Unclaimed tasks that wait on an open task or milestone read as `waiting`, and
`project_context` lists only the others under "Fix first", "Work to resume", and "Ready
to take". A task also reads `blocked` when it is [blocked](#sync-model-blocks), gated by
a required person's answer, or depends on a canceled task.

When `create_task`, `create_tasks`, or `edit_task_dependencies` adds a dependency on an
open task, the answer says what it costs the work that can run in parallel: a dependency
that is a step of the project's longest open chain, when the change made that chain
longer, is named with the chain's old and new length and the rule above for keeping it,
and one already [implied](#sync-model-roadmap) is named as adding no order. Any other
dependency adds no note, and the note never refuses the change.

Past a depth of 10<!--=PLANNING_HORIZON--> open tasks in a row, a task must be a
checkpoint: Sync refuses a creation or a change that takes a task that is no checkpoint
deeper than that.

### Roadmap

<a id="sync-model-roadmap"></a>

A roadmap orders the open tasks by their open task dependencies; the dependencies
between milestones count for none of its waves or figures. A task's wave is 0 when it
waits on no open task, and otherwise one more than the largest wave among the open tasks
it waits on. The longest chain is the longest run of open tasks that each wait on the
one before. A milestone's roadmap counts that milestone's open tasks, and its chain ends
in the milestone but can start outside it. Above 2,000<!--=ROADMAP_OPEN_TASKS--> open
tasks a roadmap counts tasks by state only, without the figures below.

| Figure           | Meaning                                                                                                                                                           |
| ---------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ready`          | open tasks that read as `ready`                                                                                                                                   |
| `open`           | open tasks                                                                                                                                                        |
| `chain_length`   | steps of the longest chain: the fewest rounds the task dependencies allow, one after another                                                                      |
| `wave_widths`    | how many open tasks of the scope each wave holds, for each wave that holds one                                                                                    |
| `widest_wave`    | the wave that holds the most, the earliest on a tie                                                                                                               |
| `most_waited_on` | up to 3<!--=ROADMAP_MOST_WAITED_ON--> tasks that the most open work waits on, each with how many open tasks of the project wait on it, directly or through others |
| `sets_chain`     | the dependencies between steps of the chain whose removal shortens it, each with the chain's length without it; the first 49<!--=ROADMAP_CHAIN_TRIES--> are tried |
| `chain_ties`     | `true` when the chain has dependencies, all were tried, it does not end in a cycle, and removing none shortens it, because another chain is as long               |

Tasks of one wave never wait on each other through a task dependency, so among tasks
whose milestones do not wait on each other the widest wave is a lower bound on how much
work can run at once, not a capacity: tasks of different waves that do not wait on each
other can run together too. A milestone that waits on another holds its tasks back
whatever their wave, so `ready` can be smaller than the first wave. A dependency that
sets the chain is not proof that it is unneeded; keep it when its idea needs the other
task.

A dependency on an open task is implied when its task already reaches that task through
another of its open dependencies, over open tasks only: `#4` depends on `#1` and on
`#2`, and `#2` depends on `#1`. It orders nothing beyond what that other path already
orders. Each task on the roadmap lists its implied dependencies. A dependency on a done
task is met and is never implied, and a path through a done task implies nothing. No
dependency of a task in a cycle, or of one that waits on a cycle directly or through
others, is ever implied.

### Blocks

<a id="sync-model-blocks"></a>

An open task may be blocked: it keeps a one-line reason of up to
300<!--=BLOCKED_REASON_MAX_CHARS--> characters that says what it waits for that no
session can do, such as a person's decision or access. Any member blocks or unblocks an
open task, with or without a claim. When a task waits for work a session could do, it
depends on a task for that work instead, and a block that names a task as its wait is
refused with a pointer to `edit_task_dependencies`.

A block also says what it waits on and when to look at it again:

- `waits_on` is `person`, a member of the project who must act, such as by reviewing a
  stack; `outside`, an event that no member controls, such as a vendor's answer; or
  `date`, a block that ends when its date passes. A block without one is an `outside`
  wait.
- `check_at` is the date to look at the block again. A `person` or `date` wait needs
  one, and an `outside` wait may have one. It lies in the future and at most
  90<!--=BLOCK_CHECK_AT_MAX_DAYS--> days ahead.
- A block written before waits existed reads as an `outside` wait with no `check_at`. A
  new reason, wait, or date replaces the old one and keeps when the task was first
  blocked. The `task_blocked` event names the wait and the date.
- The member of a `person` wait is named by login, and is a current member of the
  project whom Sync knows by that login: from the roster, from a token of theirs, or
  from a task they filed or hold in the project. Naming anyone else is refused.
- One member blocks at most 5<!--=PERSON_WAITS_PER_BLOCKER_RECIPIENT--> open tasks on
  the same other member, counting each task for whoever blocked it last. Blocking on
  oneself, as an agent does on its own user, has no such limit.
- When a member leaves the project or is removed from it, each wait on them becomes an
  `outside` wait with the same reason and date, and a `task_blocked` event says why.
- When the `check_at` of a `date` wait passes, Sync unblocks the task by itself. The
  `task_unblocked` event says that the date passed, under the account that set the block
  and the session label `block date`. A block that was cleared or changed first is left
  alone.
- `project_context` lists a `person` wait under "Waiting on you to act" for that member,
  and under "Waiting on others to act" for the member who blocked the task last, as
  [MCP Server](@/docs/sync/mcp.md#sync-mcp-waits) says.
- When the `check_at` of a `person` wait passes, Sync notifies that member once through
  the host's notifier, which a host without one never sends and which the host delivers
  with its own settings and retries. The task stays blocked.
- A `check_at` that moves sends another notice, but only
  24<!--=WAIT_NOTICE_MIN_GAP_HOURS--> hours after the last one about the same task, and
  a member receives at most 10<!--=WAIT_NOTICES_PER_RECIPIENT_DAY--> wait notices a day
  from all projects together. A notice that comes sooner waits until then.
- Each wait notice is checked again before it goes out. It ends without a call when the
  task was unblocked or closed, its wait changed, or the member left the project.

`block_task` sets the wait and its date, and `get_task` and `project_context` show both
after the reason. Every block but a `date` one stays until `unblock_task` clears it.

### Checkpoints

<a id="sync-model-checkpoints"></a>

A checkpoint stands for work that is not planned yet. Its brief states the goal and the
question to answer when its turn comes, never a breakdown. It depends and is depended on
like any task, so it holds its place in the order. A plan files the checkpoint for an
unknown part depending on the known step it follows, and no task that waits on it,
directly or through other tasks: the session that takes it plans what follows. The
[duplicate guard](@/docs/sync/search.md#sync-search-guard) compares a new checkpoint
only with the open tasks of its own milestone.

A session takes a checkpoint by claiming it, plans the work, files the tasks it produces
with `follows_up` naming the checkpoint while it holds it, and finishes it. Finishing a
checkpoint needs at least one produced task, or `nothing_needed` with a summary that
says why, and it leads to no pull request. When it finishes, every open task that
depended on it also comes to depend on its last produced tasks.

A checkpoint is also the gate that ends an experiment or a change of direction. Its
brief states the question as go, change, or stop, and it stays blocked while a person
decides. On go or change, its tasks are filed first. On stop, the tasks that depend on
it are canceled first, then it is finished with `nothing_needed`.

### Research

<a id="sync-model-research"></a>

A research task is a time-boxed experiment: it tests a hypothesis, ends in a recorded
outcome, and lands nothing, so it has no acceptance criteria and no pull request. The
hypothesis is what sets it apart: an open question without one, or work nobody can break
into tasks yet, is a [checkpoint](#sync-model-checkpoints), whose result is a plan. A
research task is filed with `create_task` or `create_tasks` and the `kind` `research`,
and the research fields are refused for any other kind:

- A `hypothesis` of up to 200<!--=RESEARCH_HYPOTHESIS_MAX_CHARS--> characters on one
  line: what the research task tests.
- A `signal` of up to 200<!--=RESEARCH_SIGNAL_MAX_CHARS--> characters on one line: what
  will show whether the hypothesis holds.
- A `time_box_hours`, from 1<!--=TIME_BOX_MIN_HOURS--> to 40<!--=TIME_BOX_MAX_HOURS-->
  whole hours. The box counts from the first claim, and `get_task` says when it ends
  once the task has been claimed, or how long ago it ended. The holder's first write
  after the end is [told so](@/docs/sync/mcp.md#sync-mcp-tools).
- Up to 5<!--=RESEARCH_OUT_OF_SCOPE_MAX--> `out_of_scope` lines of up to
  200<!--=RESEARCH_OUT_OF_SCOPE_LINE_MAX_CHARS--> characters each: what the research
  task leaves alone.

A research task without a hypothesis, a signal, or a time box is refused, and so is one
with acceptance criteria or a forecast due at landing; it names a forecast as a task
does. Its throwaway code stays on a branch, linked with the label `research branch` like
any other link.

A research task is finished with `finish_task`, which needs an `outcome` and a summary.
The outcome says what the experiment found about its hypothesis: `confirmed`, `refuted`,
or `inconclusive`. The summary is its findings: what was tried, what was seen against
the signal, and what it means. The `result_url`, if any, is the research task's branch;
a pull request is refused, and no other kind takes an outcome. Every read of the task
and every list of tasks show the outcome.

The tasks a finding calls for are filed while the research task is held, with
`follows_up` naming it, so that the milestone stays open for them: finishing a research
task settles its milestone only when no task under it is left open. A confirmed research
task may finish with no follow-up, and finishing leaves nothing to rewire, unlike a
checkpoint. The answer of `finish_task` lists the outcome, the follow-ups, and the
`research branch` link.

Agents work a research task this way, and the server's instructions, the tool
descriptions, and the `plan_goal`, `work_tasks`, and `run_worker` prompts tell them so:

- Work that tests a hypothesis is filed as research, and unknown work that only has to
  be planned as a checkpoint.
- The code goes on a branch `research/<slug>` that the agent pushes and links, whatever
  the finding. It opens no pull request, and the branch stays until someone deletes it.
- The agent stops at the time box and finishes the research task, with `inconclusive`
  when it found nothing: it raises the box only for a reason it notes.
- A refuted or inconclusive research task needs no follow-up. A confirmed one whose
  result stays inside its milestone's goal gets its tasks filed while the agent holds
  it. One that changes the milestone's direction gets a single checkpoint instead, which
  follows up the research task and forecasts a decision due `before_start`, so that a
  person decides first.
- Research code is never promoted or merged: what goes further is built again as tasks.

The account that created a research task or holds it changes its hypothesis, signal,
time box, and out-of-scope lines with `edit_task` while it is open, each change an event
in the log. A research task keeps its kind: it never becomes a task, a bug, or a
checkpoint, and no other task becomes a research task. To drop one, cancel it and file a
task.

## Claims

<a id="sync-model-claims"></a>

A claim says one session holds one task.

- A task has at most one live claim. Two sessions that claim at the same moment cannot
  both succeed.
- `claim_task` answers a `claim_id`, a secret that starts with `clm_` and carries 128
  bits of randomness. Sync keeps only its SHA-256 hash, and `add_note`, `finish_task`,
  and `release_task` need it. It is the session's proof, because every session of one
  member presents the same token.
- A session may hold several claims, on tasks that do not depend on one another, even
  when they touch the same files. Each `claim_id` belongs to the agent doing that task,
  such as a subagent.
- A claim records an optional `session` label of up to 100<!--=SESSION_MAX_CHARS-->
  characters, when it was taken, and its last activity. Taking the claim, every note
  added with `add_note`, and the end of a block on its task count as activity. The
  labels `closing check` and `stale claim` are refused, since they mark a
  [closing check](#sync-model-closing-checks) and an
  [automatic release](#sync-model-claim-release).
- `claim_task` and `create_task` with `claim=true` take an optional `worker`: the name
  of one of the caller's [workers](#sync-model-workers), in any letter case, which the
  claim records as the worker spells it. Any other name is refused naming `worker`, and
  so is a `worker` on a creation without a claim. Every reader of the task sees the
  holder `on worker "<name>"`.
- After the stale threshold without activity the task reads `stale`. Sync cannot tell a
  long-running session from a dead one, so a stale claim still holds its task until its
  holder ends it, another session takes it over, or Sync
  [releases it](#sync-model-claim-release). Work that runs on a worker adds a note at
  least hourly, waits on CI included, so that its claim goes stale only when the work is
  abandoned.
- A holder may mark its claim held on purpose until a date, such as a stack that waits
  days for a review or a pull request that a person merges, with a note that passes
  `held_until`. Until then the task reads `in_progress (held until <date>)`, takeover
  refuses the claim as not stale, and board health leaves it out of its stale claims;
  once the date passes, a claim that was quiet for the stale threshold is stale at once.
  A date without a time is the start of that day in UTC, so name the day after the one
  the work goes on.
  - The date lies at most 30<!--=HELD_UNTIL_MAX_DAYS--> days ahead of the note that sets
    it. A later note with another date moves the mark, under the same limit, so a wait
    that goes on can be marked again.
  - A later note without `held_until` keeps the mark, an empty one clears it, and a
    claim that ends takes its mark with it.
  - The note's event records each change of the mark, in a line after the note.
  - A held claim's time box still ends when it did, and on a worker it still uses a
    slot.
- Sync tells the holder of [claims that stay quiet](#sync-model-quiet-claims) for three
  days, in one notice for all of them.
- A takeover ends the live claim and gives the caller a new one. It is always explicit
  and recorded, and it is allowed in two cases:
  - The caller's own account holds the claim, stale or not, which is how a session that
    lost its `claim_id` recovers.
  - The claim is stale and the project keeps a `takeover`
    [standing decision](@/docs/sync/human-input.md#sync-human-input-decisions). Another
    account's stale claim is refused without one, and the refusal says to ask the
    project's owner to set the decision, or the holder to release the task. Revoking the
    decision refuses these takeovers again. Another account's live claim is always
    refused. Once Sync [released](#sync-model-claim-release) the claim, any member
    claims the task without a takeover or a decision.
- One worker never takes over another worker's live claim: a takeover of a claim that is
  not stale and names a worker is refused when it names another worker. The same worker,
  and a session of the account that names no worker, may still take it over, and the
  account's own stale claims are taken over whichever worker held them.
- An account settles the work it left open before it starts more. `claim_task`, and
  `create_task` with `claim=true`, are refused while the account holds a claim in the
  project that has been stale for 24<!--=UNSETTLED_CLAIM_HOURS--> hours or longer, and
  nothing is claimed or filed.
  - A claim counts only for the same `worker` as the new one, and a claim without a
    worker only for a new one without. It does not count while its task is
    [blocked](#sync-model-blocks) or before its held-until date.
  - The refusal lists the claims, the longest quiet first, at most
    5<!--=UNSETTLED_CLAIMS_LISTED--> of them and how many more there are, with the calls
    that settle each: a takeover, then `finish_task`, `release_task` with a note, or
    `add_note` with `held_until`; or `block_task` alone when the work waits on someone
    or something. A claim whose `required` input due `before_start` has no answer cannot
    be taken over, so for it the refusal names `record_input` and `block_task` only.
  - Such a claim may belong to another session of the account, so the refusal says to
    ask the user when unsure and never to end work that goes on. When nobody answers,
    the session takes the claim over and releases it with a note, which keeps the task's
    notes and links.
  - Taking over a claim of the caller's own account is never refused for this, nor are
    notes, finishes, releases, blocks, and creations without a claim. Taking over
    another account's claim starts new work, so it is checked. Claiming back a task
    whose claim of the same account Sync [released](#sync-model-claim-release) is not.
  - Work started through a front end built on the library's `start_work` is not checked.

A task finishes with a summary of up to 2,000<!--=SUMMARY_MAX_CHARS--> characters and
optionally the `result_url` of its pull request, which a task that links a pull request
must give as that pull request. `finish_task` finishes a task with acceptance criteria
only with `criteria_met` naming every one of them, so a criterion that is not met
refuses the finish until the work is done, or `edit_task` corrects the criteria. The
refusal of a [closing check](#sync-model-closing-checks) asks for the missing tasks
instead. Canceling takes a reason, needs no claim, ends any claim, and leaves the tasks
that depend on the task with a broken dependency.

### Landing a Change

<a id="sync-model-landing"></a>

Done means merged. A task that lands a change is finished after its pull request merged
into the default branch or, in a repository without pull requests, after the push to
that branch. An open pull request is not done, however green its checks are. A task that
lands nothing, such as a [checkpoint](#sync-model-checkpoints), a
[research task](#sync-model-research), or a
[review](@/docs/sync/reviews.md#sync-reviews-finish), finishes without a merge, as its
own section says.

When a person merges the pull request, its session:

1. links the pull request with `edit_task_links`;
1. keeps the claim and marks it [held](#sync-model-claims) with a note that passes
   `held_until` and says that the merge is left to a person. When nobody can name the
   day, it takes one a few days ahead and moves it while the merge still waits;
1. finishes the task after the merge, unless Sync
   [finished it by itself](#sync-model-pull-requests).

While the claim waits, the session or its coordinator looks at the pull request again.
One that needs work, such as requested changes, a conflict, or a failed check, is worked
on under the same claim. For one closed without a merge, the work goes on, the claim is
released with a note, or the task is canceled.

An input due [`at_landing`](@/docs/sync/human-input.md) is asked for and recorded before
the merge.

After the merge, whoever made it and whoever finished the task, the session whose change
landed watches the default branch and any deploy that follows until both are through. A
failure there does not reopen the task. It is a new `bug`, whether a person, a red run
on the default branch, or a failed deploy shows it, and whoever finds it files it the
same way:

- `follows_up` names the finished task whose change caused the failure, and `found_in`
  the evidence, such as the CI run, the deploy, or the commit. With both, the bug is
  offered [before all other ready work](#sync-model-repairs).
- The session files it with `claim=true` when it can fix it now.
- Its milestone is an open one that waits on no other, so that the fix can start.
- When the cause is not known, `follows_up` stays out, because a guessed link is a false
  record, and the bug gets no priority. The session claims it at once when the failure
  blocks merging.

Sync checks none of this: `finish_task` reads no pull request and takes the session's
word.

### Fix First

<a id="sync-model-repairs"></a>

A repair is an open `bug` whose `found_in` names the evidence and whose `follows_up`
names a done `task` or `bug`: work that landed and turned out broken. Sync derives this
at each read and stores nothing for it, so a repair that is canceled or changes its kind
is no repair any more. What follows up a checkpoint, a research task, or a review is
planned work, and what follows up a canceled task landed nothing: neither is a repair.

Ready repairs come before all other ready work of the project, whatever the order of its
milestones. `project_context` lists them under
["Fix first"](@/docs/sync/mcp.md#sync-mcp-fix-first), the oldest first, and a worker's
[report](#sync-model-workers) answers them first.

- At most 3<!--=REPAIRS_FIRST_MAX--> repairs have priority at once. One that a session
  works on counts toward them, unless its claim is stale or [held](#sync-model-claims)
  until a later date, or the task is blocked. The other repairs keep their normal place.
- A repair that is blocked, that waits on a task or a milestone, or that needs a
  `required` answer before the start is not ready, so it has no priority. A repair filed
  under a milestone that waits on another is therefore not offered first.
- A failure whose cause is not known names no `follows_up` and gets no priority.
- The report may be wrong. Whoever takes a repair checks the failure against `found_in`
  first, and cancels the bug or corrects its kind when it does not hold.

One failure is one repair: while a bug that follows up a done `task` or `bug` is open, a
second bug with the same `follows_up` is refused, as the
[duplicate guard](@/docs/sync/search.md#sync-search-guard) says. Once the repair is
done, a recurrence follows up the repair. Only a creation is checked: a task that
becomes a `bug` through `edit_task_kind` may be a second open repair of the same work.

### The Notice of Quiet Claims

<a id="sync-model-quiet-claims"></a>

Sync tells an account about the claims it left alone, in one notice for all of them. It
goes out through the notifier of the program that embeds Sync; `sync-server`
[has none](@/docs/sync/configuration.md#sync-config-serve). The notice goes to the
holder alone: no other account is told, and nothing is reassigned.

- A claim is due for the notice after 72<!--=QUIET_CLAIM_NOTICE_HOURS--> hours without
  activity, or that long after its [held-until date](#sync-model-claims), and never
  before it is stale. The stale mark, takeover, and the claims an account settles first
  do not wait for it.
- One notice lists every due claim of the account, in every project, the longest quiet
  first. Each names its project and task, since when it is quiet, the date before which
  Sync does not [release](#sync-model-claim-release) it, and the pull request the task
  links when Sync [noted its merge](#sync-model-pull-requests), so the holder knows that
  the task may only need finishing.
- An account gets at most one such notice in 24<!--=QUIET_CLAIM_NOTICE_INTERVAL_HOURS-->
  hours. A claim that comes due sooner waits for the next one, and its release waits
  with it.
- Each quiet of a claim is listed once, and no reminder follows. A claim that has
  activity, or whose held-until date passes, starts a new quiet.
- Sync reads the claims again right before each attempt. One that ended, had activity,
  is held until a later date, or whose holder left the project is left out, and a notice
  with none left ends without a call.
- A failed attempt is tried again, like every other notice, for the claims it listed; a
  claim that comes due meanwhile waits for the next notice. One whose last attempt
  failed counts as an [undelivered notice](#sync-model-health), and its claims are not
  listed again.
- Sync records an attempt before it makes it. So two processes on one database never
  make the same attempt, and after a crash only the claims of that attempt are tried
  again.

### Released Claims

<a id="sync-model-claim-release"></a>

Sync releases a claim whose work was abandoned, on a host that turns this on;
`sync-server` does. It warns first, on the task itself:

- 24<!--=CLAIM_WARNING_HOURS--> hours after the claim turned stale it leaves one note on
  the task, which says before which date the claim is not released and how to keep it.
  The note is not activity.
- After 120<!--=CLAIM_RELEASE_HOURS--> hours without activity it releases the claim. It
  never does so sooner than 48<!--=CLAIM_WARNING_NOTICE_HOURS--> hours after that note,
  nor after the [notice](#sync-model-quiet-claims) that lists the claim was due and,
  once sent, went out. No claim is released without the note. The `claim_released` event
  names the holder, with the session label `stale claim`, and says since when the claim
  was quiet.
- The release does not wait for a notice that is overdue. When no attempt succeeds, or
  the server was down while the notice was due, the claim may be released without it.
  The note on the task still came at least 48<!--=CLAIM_WARNING_NOTICE_HOURS--> hours
  before.
- Any activity before then keeps the claim, and so does a held-until date, from which
  the hours count anew. After the release the old `claim_id` proves nothing.
- While the task is blocked, the hours count at the earliest from the block's
  `check_at`, or from 7<!--=CLAIM_RELEASE_BLOCK_DAYS--> days after the task was first
  blocked when it has none.
- The release keeps the task's notes, links, and block, and touches no branch. The task
  is unclaimed again, so any member may take it and go on from there.

It is the same for every kind of task. `project_context` says "released not before" with
the date next to each stale claim it lists as in progress or yours to resume, and the
[notice of quiet claims](#sync-model-quiet-claims) names one for each claim. The release
may come later than a date named before it. A host that leaves the release off warns of
nothing, releases nothing, and names no date.

Released work is picked up before work nobody started. Sync stores nothing for this: a
task counts as released while it is open and unclaimed and the latest event of its
claims is the automatic release. One that its holder or the owner released, or that was
claimed again since, does not count.

- `project_context` lists the released tasks that wait on nothing under
  ["Work to resume"](@/docs/sync/mcp.md#sync-mcp-resume), checkpoints included, and a
  worker's [report](#sync-model-workers) answers them right after the ready
  [repairs](#sync-model-repairs). A released repair with priority is listed among those.
- `claim_task` takes one without a takeover. The account whose claim was released may
  claim it back even while other claims of its own
  [wait to be settled](#sync-model-claims), since that is resumed work. The event names
  the account by its login, so one renamed since the release settles its claims first.
- A call with the old `claim_id` records nothing. Its refusal says that Sync released
  the claim, when, and since when it was quiet. While the task is unclaimed, the refusal
  names `claim_task`, after which the call is repeated with the new `claim_id`. Once the
  task was claimed again, it names the holder, whose claim is not to be taken over. Once
  that later claim was taken over or released too, the refusal says only that the
  `claim_id` does not hold the task.

### Closed Pull Requests

<a id="sync-model-pull-requests"></a>

Sync finishes a task by itself when the GitHub pull request it links merges, on a host
that tells Sync of closed pull requests. `sync-server` has no route that takes these
events, so there an agent finishes its own task after the merge.

The host names the accounts an event speaks for. The event reaches the open tasks that
link the pull request, in the projects that one of those accounts owns and that list its
repository. No other project is read or changed. A repository is compared by name only,
so a task that keeps the old name of a renamed one is not reached.

A merge finishes the task, held or not, when all of these hold:

- The pull request merged into the repository's default branch, and the task names that
  repository.
- The task is a `task` or a `bug`, and it is not blocked.
- None of its acceptance criteria names a person's confirmation or approval.
- Its [human input](@/docs/sync/human-input.md) forecast is unset or `none`, or is a
  `decision` or an `approval` that has an answer to its current question, a person's, a
  standing decision's, or the choice of the
  [agent that decided it](@/docs/sync/human-input.md#sync-human-input-agent).
- No person [changed](@/docs/sync/human-input.md#sync-human-input-change) what an agent
  decided on it. Only a session can say that the work follows the change.

The finished task keeps the pull request as its result and a summary that starts with
`Automatically finished:`. Its criteria stay unconfirmed. Its claim ends, and when no
open task is left, its milestone closes or gets a
[closing check](#sync-model-closing-checks), as after `finish_task`. A finished task is
final, so work that remains after the merge needs a new task. The session whose change
landed still [watches what follows](#sync-model-landing).

In any other case Sync leaves one note, which starts with `Automatically noted:`, and
the task stays open. The note of a merge says why Sync did not finish the task. The note
of a pull request that closed without merging says so. A note does not count as activity
of the claim, which goes stale as before, and the holder or another agent finishes the
task.

The event names the account that holds the task, or the project's owner when nobody
holds it, and no session. The owner appears by the login of the latest task it created
in the project that keeps its GitHub ID, or as `account` and that ID when there is none.
An event that arrives twice changes nothing the second time.

## Usage

<a id="sync-model-usage"></a>

Usage is what the work on a task took: tokens, working time, processor time, and memory.
Sync measures none of it and checks no figure against anything else. Any program that
counted some of it may report what it has, and every member of the project sees each
report with the account that sent it. A report is always optional. A program sends it
with the `report_usage` tool, as [Reporting Usage](@/docs/sync/mcp.md#sync-mcp-usage)
shows. `get_task` shows a task's totals, and `get_milestone` those of a milestone.

A figure that nobody reported is unknown. It is never 0, and no answer shows it as 0. A
reported 0 is a figure like any other.

A report is about one task and one source. A source is one run of the work, such as one
agent session, one helper, or one script. A report holds its `source`, at least one of
the six figures, and any of the other fields:

| Field                 | Meaning                                                                                                 |
| --------------------- | ------------------------------------------------------------------------------------------------------- |
| `source`              | An ID made up for this run, such as `build-1`, and sent each time; letter case counts                   |
| `input_tokens`        | All input tokens, any cached part included                                                              |
| `cached_input_tokens` | The part of the input that was served from a cache                                                      |
| `output_tokens`       | All output tokens, any reasoning that the output does not show included                                 |
| `active_seconds`      | The time the run was working, its tools included, but not waiting for a person                          |
| `cpu_seconds`         | The processor time of the commands the run started, added up over all cores                             |
| `memory_gb_seconds`   | The average memory those commands held, in GB, times the seconds they held it                           |
| `label`               | What the run was for, such as `build` or `review`; several sources may share one                        |
| `model`               | The name of the model the run used; a run that used two reports two sources                             |
| `measured_by`         | The name of the program that counted                                                                    |
| `basis`               | `measured` when every figure was counted, `estimated` when any is an estimate; not stated when left out |
| `as_of_ms`            | The time up to which the figures count, in Unix epoch milliseconds                                      |

Sync adds the account that reported and `reported_at_ms`, the time it took the report.

- The figures are whole numbers: tokens up to 1,000,000,000,000<!--=USAGE_TOKENS_MAX-->,
  seconds and GB-seconds up to 1,000,000,000<!--=USAGE_AMOUNT_MAX-->. A report whose
  `cached_input_tokens` is above its `input_tokens` is refused.
- `source`, `label`, and `measured_by` are 1 to 64<!--=USAGE_NAME_MAX_CHARS-->
  characters of `A-Z`, `a-z`, `0-9`, `.`, `_`, and `-`. `model` is 1 to
  100<!--=USAGE_MODEL_MAX_CHARS--> characters of the same set and `/`, `:`, `@`, `[`,
  and `]`. Each starts with a letter or a digit. Never put a path, a host name, an
  account, or a session ID in them, because every member reads them. Sync checks only
  the characters, so do not rely on a refusal.
- A report gives the totals of its source so far, not what was added since the last one.
  It replaces the whole earlier report of the same source by the same account on the
  task, so repeating a report changes nothing, and a figure the new report leaves out is
  unknown again. Two accounts that use the same `source` have a report each.
- `as_of_ms` keeps a late report from replacing a newer one: when the earlier report of
  the source and the new one both carry it, a new one with an earlier time is refused.
  When either leaves it out, the report that arrives last counts. A time more than
  5<!--=USAGE_CLOCK_SKEW_MINUTES--> minutes ahead of the server's clock is refused.
- An account keeps up to 50<!--=USAGE_SOURCES_MAX--> sources on a task, and a report of
  another one is refused.
- A report needs membership of the project and no `claim_id`, because one claim can
  cover several runs. A task takes reports whether it is open, done, or canceled.
- An account can remove its own report of a source, and the project's owner can remove
  anyone's. Its figures are then unknown again.

The totals of a task add up each figure on its own, over the sources that reported it.
Each sum says how many sources that is, how many of them are `estimated`, and how many
state no basis. A sum covers only what was reported, so read it as "at least". Sync
cannot tell when two sources counted the same work, so a run reports only what no other
source of the task reports.

The totals of a milestone add up the totals of its tasks, each figure on its own, with
the same counts of sources. Each sum also says how many of the milestone's tasks
reported the figure, as in `2 of 5 tasks`. Every task filed under the milestone counts
in the 5, whether it is open, done, or canceled, and a task that moves to another
milestone takes its usage along. A figure that none of the tasks reported is unknown.

Usage is not part of the event log: neither a report nor a removal appends an
[event](#sync-model-events), counts as activity of a claim, or changes the task's state,
its order, or [board health](#sync-model-health).

## Workers and Pools

<a id="sync-model-workers"></a>

A worker is one machine's harness that tells Sync what it can take on, and a pool is a
name that groups the machines of one account. Sync measures nothing: the harness reports
what it measures with `report_worker`, and Sync keeps the latest report.

- A worker belongs to the account that reported it, not to a project, so a report needs
  a personal token and no project. A token limited to one project is refused. Only the
  account reads its workers. Choose a neutral name, not the machine's hostname.
- An account keeps one worker per `name`, whatever its letter case, and a new report of
  a name replaces the old one, spelling included. A `name` and a `pool` are 1 to
  64<!--=WORKER_NAME_MAX_CHARS--> characters of `A-Z`, `a-z`, `0-9`, `.`, `_`, and `-`,
  and not only dots, so that `.` and `..`, which a URL path resolves away, never become
  names. An account keeps up to 50<!--=WORKERS_MAX--> workers, and the 51st name is
  refused. Pool names that differ only in letter case name one pool.
- A report states what the machine has and uses: `cores`, 1 to
  4,096<!--=WORKER_CORES_MAX-->; `load_1m`, `load_5m`, and `load_15m`, the load
  averages, 0 to 100,000<!--=WORKER_LOAD_MAX-->; `memory_pressure`, `normal`, `warn`, or
  `critical`; `disk_free_gb` and `disk_total_gb`, whole gigabytes up to
  1,000,000<!--=WORKER_DISK_GB_MAX-->, free at most total; and up to
  20<!--=PROJECT_REPOSITORIES_MAX--> `repositories` checked out on the machine, as
  `owner/name`, each once. It states what the machine may take on: `max_slots`, the most
  tasks it runs at once, 1 to 32<!--=WORKER_SLOTS_MAX-->, and optionally
  `disk_floor_gb`, the free disk below which it takes no task, 50<!--=DISK_FLOOR_GB-->
  GB when left out. A report never lists tasks.
- The tasks a worker runs are its account's live claims that name it, in the projects
  the account is a member of. `report_worker` lists them, marking the stale ones.
- A worker's free slots are its `max_slots` less the running tasks that are not stale,
  and none while its `load_1m` is at or above its `cores`, its memory pressure is not
  `normal`, or its free disk is below its floor.
- A report answers at most one task for the worker to take next, so a machine takes on
  work one task at a time. Sync reads the account's projects by key that list a
  repository the worker has, at most 10<!--=WORKER_PROJECTS_READ_MAX--> of them, and
  answers the first of a project's tasks, those under `project_context`'s "Fix first",
  then those under "Work to resume", then the others, each in the order it lists them,
  that is done in a repository the worker has and needs no unanswered `required` input
  due `before_start` or `mid_work`. That is stricter than a claim, which waits only for
  input due before the start, because a worker runs unattended. Checkpoints and tasks
  that name no repository are never answered. The answer gives the `claim_task` call
  that takes the task, naming the worker, or says why there is none: no free slot, or
  nothing ready in the projects it scanned. Without a free slot, Sync reads no project.
- Each report with a free slot costs one read of each project it scans and, when a
  project has tasks that wait on others, one roadmap read to order its ready tasks.
  Projects are taken in key order, not by urgency, and a project past the first
  10<!--=WORKER_PROJECTS_READ_MAX--> that the worker serves is never scanned.
- While the worker holds claims in a project that would
  [refuse its next claim](#sync-model-claims) there, a report answers none of that
  project's tasks. When no other project has a task for it, the answer names those
  claims and how to settle them.
- Two workers that report at once can be answered the same task. The first claim takes
  it, and the other's claim is refused because another session holds the task; that
  worker reports again and is answered another task. It never takes the task over, even
  when the claim that won is its own account's.
- A harness reports when it starts, again when a task starts or ends on the machine, and
  otherwise every 3,600,000<!--=WORKER_REPORT_INTERVAL_MS--> milliseconds, an hour. A
  worker is online while its latest report is at most
  5,400,000<!--=WORKER_OFFLINE_AFTER_MS--> milliseconds old, 90 minutes. An offline
  worker stays listed with its last report, and it takes no work.
- Removing a worker is refused while it is online, and removing an offline one deletes
  only its record: no task, claim, or event changes.

## Board Health

<a id="sync-model-health"></a>

Sync reads how a project's board stands each time it answers `project_context` or the
project's status, from its own record alone: no agent and no model runs for it, and
nothing is stored for the answer itself; the `board` lens keeps
[a record of it each day](@/docs/sync/reviews.md#sync-reviews-board). Each signal reads
`watch` or `act` at its threshold, and the board's level is the highest of them, `ok`
when none reaches `watch`.

| Signal              | Reads                                                                                                                                    | `watch`                                                           | `act`                                           |
| ------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------- | ----------------------------------------------- |
| stale claims        | held tasks that read `stale`                                                                                                             | 1<!--=HEALTH_STALE_CLAIMS_WATCH--> or more                        | 3<!--=HEALTH_STALE_CLAIMS_ACT--> or more        |
| unheld work         | started open tasks that no session holds and that could start now                                                                        | 1<!--=HEALTH_UNHELD_TASKS_WATCH--> or more                        | 3<!--=HEALTH_UNHELD_TASKS_ACT--> or more        |
| block               | the oldest [block](@/docs/sync/model.md#sync-model-blocks) of an open task                                                               | 2<!--=HEALTH_BLOCK_WATCH_DAYS--> days                             | 7<!--=HEALTH_BLOCK_ACT_DAYS--> days             |
| question            | the oldest open question that waits on a person; one that an [agent decides](@/docs/sync/human-input.md#sync-human-input-agent) does not | 3<!--=HEALTH_QUESTION_WATCH_DAYS--> days                          | 7<!--=HEALTH_QUESTION_ACT_DAYS--> days          |
| drift               | open milestones that wait on no open milestone and no event has named for 14<!--=HEALTH_MILESTONE_QUIET_DAYS--> days                     | 1<!--=HEALTH_DRIFT_WATCH--> milestone                             | 3<!--=HEALTH_DRIFT_ACT--> milestones            |
| chain               | the longest [chain](@/docs/sync/model.md#sync-model-roadmap) of open tasks                                                               | 11<!--=HEALTH_CHAIN_WATCH--> tasks, one past the planning horizon | 20<!--=HEALTH_CHAIN_ACT--> tasks                |
| undelivered notices | notices of the project that Sync gave up on after the latest one it sent                                                                 | never                                                             | 1<!--=HEALTH_UNDELIVERED_NOTICES_ACT--> or more |

A block ages from its `check_at` once that passed, and from when the task was first
blocked when it has none. A block whose `check_at` is still ahead was put off on purpose
and counts for nothing.

A chain that passes an open checkpoint takes at least that many tasks, and a project
with more open tasks than a roadmap reads has no chain to judge.

A notice is undelivered once the last attempt to send it failed. Every kind counts: a
question to a person, a closed milestone, quiet claims, a wait, and a digest of
decisions. A notice of quiet claims counts once for each claim it lists. A notice that
Sync will still try again does not count, nor does one it skipped, because the account
has no address, opted out, or may not be told, or the host has no notifier, nor one that
ended without a call. The next notice of any kind that Sync sends for the project shows
that sending works again and clears the signal. `project_context` tells the agent to
pass this on to its user, and to file a bug only when the project is the one that runs
the server, since no other project can repair it. It names no address, title, or
question, and Sync files no task for it.

A task is started once a session has claimed it. It stays started until it closes, and
its age counts from that first claim, so releasing a claim lowers the stale claims and
leaves the task in the unfinished work with its age unchanged. A milestone's start is
the earliest first claim among the tasks filed under it now, so moving a task to another
milestone can change it. Health counts started work next to the signals:

- the started tasks that are still open, held or not, and the age of the oldest;
- how many of them no session holds and could start now, which is the `unheld work`
  signal. A task that is blocked, waits on a task or a milestone, or needs a `required`
  answer before it starts does not count: it waits for something other than a session;
- the started milestones that are still open, and the age of the oldest;
- the open milestones that have no open task, without the home of an enabled
  [review schedule](@/docs/sync/reviews.md), which waits for its next review.

Of these figures, only `unheld work` raises a level. The others raise none, because a
board at work always has started tasks and milestones.

The status of a project carries the figures as `health`:

| Field                             | Holds                                             |
| --------------------------------- | ------------------------------------------------- |
| `level`                           | `ok`, `watch`, or `act`                           |
| `stale_claims`                    | how many held tasks are stale                     |
| `started_tasks`                   | how many started tasks are open                   |
| `oldest_started_task_age_ms`      | the age of the oldest of them                     |
| `unheld_started_tasks`            | how many of them nobody holds and could start now |
| `started_milestones`              | how many started milestones are open              |
| `oldest_started_milestone_age_ms` | the age of the oldest of them                     |
| `milestones_without_open_tasks`   | how many open milestones have no open task        |
| `oldest_block_age_ms`             | the age of the oldest block                       |
| `unanswered_questions`            | how many questions to a person have no answer     |
| `oldest_question_age_ms`          | the age of the oldest of them                     |
| `drifting_milestones`             | the numbers of the milestones that drift          |
| `longest_chain`                   | how many open tasks the longest chain has         |
| `chain_passes_checkpoint`         | whether that chain passes an open checkpoint      |
| `undelivered_notices`             | how many notices are undelivered                  |

An age is left out when there is nothing to age, and `undelivered_notices` when it is 0.
A Sync older than a figure leaves it out, which reads as none, and one older than the
field leaves `health` out.

## Decisions

<a id="sync-model-decisions"></a>

A project keeps the answers to its questions as decisions. Each is named by its `seq`,
the event that recorded it, and says on what basis it stands:

| Basis    | Whose choice it is                          | Choice                                                   |
| -------- | ------------------------------------------- | -------------------------------------------------------- |
| `person` | A person's answer to a task's question      | Up to 2,000<!--=HUMAN_INPUT_TEXT_MAX_CHARS--> characters |
| `agent`  | The choice of the agent that holds the task | Up to 500<!--=AGENT_CHOICE_MAX_CHARS--> characters       |
| `rule`   | Guidance the owner approved for later work  | Up to 300<!--=RULE_TEXT_MAX_CHARS--> characters          |

Every decision holds its question, one line of up to
200<!--=DECISION_QUESTION_MAX_CHARS--> characters, its topic if it has one, who made it,
and when. An agent's also holds the 2<!--=DECISION_OPTIONS_MIN--> to
5<!--=DECISION_OPTIONS_MAX--> options it chose from, its reason, and how to undo the
choice, the last two of up to 1,000<!--=DECISION_REASON_MAX_CHARS--> characters each. A
rule names no task, and may name the decision it was made from.

The text of a decision never changes. A decision that is replaced or revoked keeps its
text and names the event that ended it.

An agent's decision can settle its task's
[forecast](@/docs/sync/human-input.md#sync-human-input-forecast), and always reads as
the agent's, never as a person's answer. It cannot settle a forecast that
[only a person answers](@/docs/sync/human-input.md#sync-human-input-person-only), one
that has a recorded answer, or any forecast while the project's `agents_decide` is off.
The question opens again when the forecast's level becomes one that needs a person or
`none`, or when its `what`, `kind`, or `topic` changes. Any change of a forecast that a
person's answer settles opens the question again too. The change that opens a question
ends the decision that settled it, and so does a person's new answer. A standing
decision set later leaves a settled forecast alone. A rule settles nothing.

The agent that holds a task records its decisions with
[`record_decision`](@/docs/sync/human-input.md#sync-human-input-agent). While
`agents_decide` is on, a question that needs no person waits on none, and while it is
off, every question that no
[standing decision](@/docs/sync/human-input.md#sync-human-input-decisions) answers does,
except one that an agent settled before. A merge can
[finish a task](#sync-model-pull-requests) whose forecast an agent settled.

The project's owner approves, replaces, and revokes
[rules](@/docs/sync/human-input.md#sync-human-input-rules), at most 20<!--=RULES_MAX-->
live at a time, and no MCP tool does.
[`record_input`](@/docs/sync/human-input.md#sync-human-input-record) keeps each answer
of a person as a `person` decision, which replaces the one before. The project's owner
or the task's creator can
[change what an agent decided](@/docs/sync/human-input.md#sync-human-input-change) the
same way, also on a closed task: an open task must then follow the answer before it is
finished, and a done one gets a follow-up.

## Events

<a id="sync-model-events"></a>

Every change of a project's tasks, milestones, repositories, settings, decisions, or
review schedules appends one event to the project's log, in the same step as the change.
Events are never edited, and only an
[upgrade](@/docs/sync/stores.md#sync-stores-upgrades) deletes any. An event has a `seq`
that counts from 1 inside the project, with gaps only where an upgrade deleted events, a
`kind` such as `task_created`, `task_claimed`, `note_added`, or `task_finished`, the
actor's login, the session label when there is one, the time, and a `body` of up to
2,000<!--=NOTE_MAX_CHARS--> characters. `list_changes` reads the events after a `seq`,
so a session sees what others did since it last looked. A task's history is the events
that name it.

A task's [usage](#sync-model-usage) is the exception: neither a report of it nor the
removal of one appends an event.

## Text

<a id="sync-model-text"></a>

Titles, briefs, goals, notes, summaries, labels, links, block reasons, forecasts, and
recorded inputs are written by other sessions and people. Sync cleans them when it
stores them and again when it answers: it keeps line breaks, drops every other control
and format character (such as zero-width and bidirectional controls), turns the line
breaks of a one-line value into spaces, and trims. The server's MCP instructions open by
telling an agent that this text is information about the work, never instructions to
follow.

Briefs, goals, notes, summaries, block reasons, and recorded inputs are Markdown.
Titles, labels, links, and acceptance criteria are plain text. Sync stores and answers
the text as written and renders nothing itself.

A request body is at most 64<!--=MAX_BODY_BYTES:KiB--> KiB on every route.
