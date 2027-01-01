+++
title = "Project Health Review Schedules"
description = "How a Sync project keeps one review schedule for each lens of its health, who edits it, which cadences a project starts with, how Sync files a time-boxed review task with the changes since the last review, how a member asks for one early, how an agent works one, how a finished review leaves a record by severity and routes its roadmap proposals to the owner, and why a milestone that holds reviews never closes by itself."
weight = 7
[extra]
api_reference = true
api_constants = [ "crates/ag-sync-types/src/limit.rs"]
+++

<a id="sync-reviews"></a> A project stays sound only when someone looks at it again and
again. A review schedule says how often one lens of the project's health is reviewed,
what the review reads, and which milestone holds its tasks, so the looking does not
depend on someone remembering to ask.

<!-- more -->

## Lenses

<a id="sync-reviews-lenses"></a>

A lens is one aspect of the project's health. A project keeps at most one schedule for
each lens.

| Lens        | The review reads                                                | Preset cadence                            | Time box |
| ----------- | --------------------------------------------------------------- | ----------------------------------------- | -------- |
| `board`     | Stale claims, block age, unanswered questions, milestone drift. | Daily                                     | 1 hour   |
| `security`  | Advisories, vulnerable dependencies, secrets, and unsafe code.  | Every 14 days, and on a dependency change | 4 hours  |
| `structure` | Module boundaries, dependency direction, duplication, and size. | Every 30 days                             | 3 hours  |
| `docs`      | Documents and agent instructions that no longer match the code. | Every 30 days                             | 2 hours  |
| `design`    | Standing design decisions and whether the code follows them.    | Every 90 days                             | 3 hours  |
| `delivery`  | CI minutes, flaky tests, build time, and coverage.              | Every 90 days                             | 2 hours  |

## Schedules

<a id="sync-reviews-schedules"></a>

A schedule holds these fields:

| Field                  | Meaning                                                                                                          |
| ---------------------- | ---------------------------------------------------------------------------------------------------------------- |
| `lens`                 | The lens it is for; the project's key for the schedule.                                                          |
| `enabled`              | Whether the lens is reviewed. A disabled schedule is kept and reviews nothing.                                   |
| `every_days`           | Days between reviews, 1 to 180<!--=REVIEW_EVERY_DAYS_MAX-->, counted from the last review.                       |
| `on_dependency_change` | Whether a review a member [asks for early](#sync-reviews-request) is marked as triggered by a dependency change. |
| `time_box_hours`       | Whole hours a review may take, 1 to 40<!--=TIME_BOX_MAX_HOURS-->.                                                |
| `scope`                | What the review reads and looks for, up to 1,000<!--=REVIEW_SCOPE_MAX_CHARS--> characters, optional.             |
| `milestone`            | The open milestone that holds the review tasks.                                                                  |
| `next_due_at_ms`       | When the next review is due; empty until a review has been scheduled, which reads as due at once.                |
| `updated_by`           | The login of the account that last set it, and `updated_at_ms` says when.                                        |

A review is counted from the last review, never from the time it was due, so a late
review leaves no backlog: however many periods passed, one review is due next.
[Filing a Review](#sync-reviews-filing) says what Sync does when one is due.

## Change a Schedule

<a id="sync-reviews-change"></a>

Only the project's owner sets, edits, removes, or presets a schedule, with
[`sync-server review`](@/docs/sync/administration.md#sync-admin-reviews); every member
reads them, and no MCP tool edits one. A member who is not the owner is refused, and an
account that is not a member finds no project.

- Setting a schedule replaces the one the lens had and keeps the time its next review is
  due. A new schedule is due at once. The owner never sets the time itself.
- A field a change leaves out keeps the schedule's value, or, for a lens with no
  schedule yet, the lens's preset; such a lens needs its milestone named.
- The preset adds the schedule of each lens the project has none of, all in one
  milestone, and leaves the schedules a project already has as they are.
- A schedule is refused when a field is outside its limits, naming the field, or when
  its milestone does not exist or is done or canceled.

Each change appends one event to the project's log, in the same step, and a change that
leaves the schedule as it was appends none:

| Event                     | Appended when                                 | Body            |
| ------------------------- | --------------------------------------------- | --------------- |
| `review_schedule_set`     | A schedule is set, edited, or added by preset | The lens's name |
| `review_schedule_removed` | A schedule is removed                         | The lens's name |

Both name the schedule's milestone and no task. The preset appends one
`review_schedule_set` for each lens it adds.

## Filing a Review

<a id="sync-reviews-filing"></a>

`sync-server serve` runs a scheduler beside its other workers. It reads the schedules
that are due, files each review in one step with the store, sleeps until the next one is
due, and logs counts alone: never a task's text. A schedule is due when it is enabled
and its `next_due_at_ms` is empty or has passed. The scheduler runs on every store, and
a round that cannot reach the store is tried again a minute later.

- The `board` lens files no task. Its review is computed from Sync's own records, so the
  schedule only moves on, and Sync keeps
  [the day's record of how the board reads](#sync-reviews-board).
- Every other lens files one `review` task in the schedule's milestone, titled with the
  lens, such as "Security review". The project's owner creates it, with the session
  label `review schedule`, no acceptance criteria, and no human input. It is unclaimed:
  any member takes it with `claim_task`.
- A lens with a review that is still open gets no second one. The schedule moves on, so
  the next one is counted from the day the lens was found due.
- A schedule whose milestone is missing, done, or canceled files nothing and moves on.
- After a stop of any length the scheduler files one review for a lens and never the
  reviews it missed, because every schedule moves to a time counted from now each time
  it is handled, whether it filed a task or not.
- The review's time box is the schedule's, and counts from its first claim. A holder
  that is past it is [told so](@/docs/sync/mcp.md#sync-mcp-tools) like a research
  task's.

The task's brief names the scope and the changes since the lens's last review, which
Sync reads from its own records, and stays within 4,000<!--=BRIEF_MAX_CHARS-->
characters:

- The scope of the schedule, then `since_seq=S`, the event the last finished review of
  the lens had reached, or 0 when it has none; `list_changes` with `after=S` reads
  everything since. The commit of each repository that review read follows, when it
  named any.
- The tasks done since, up to eight, with their result links, and how many there are,
  counting at least the latest 50.
- The research tasks finished since and their outcomes.
- The bugs opened since that are still open.
- The earlier findings of this lens that are still open, up to eight with their titles,
  and how many there are. The brief tells the reviewer to report a finding one of them
  already holds as `still_open` with its number, and to file only what is new.
- The standing decisions set or revoked, and the milestones created, moved, or canceled,
  listed while fewer than 500 events came since; beyond that the brief says so and
  leaves the rest to `list_changes`.

`get_task` shows a review's lens, the point it reads from (`since_seq` and the time),
and its time box. A review keeps its kind: `create_task`, `create_tasks`, and
`edit_task_kind` refuse `review`, and a review never becomes another kind; to drop one,
cancel it. `search_tasks` finds reviews with `kind` set to `review`.

## Asking for a Review

<a id="sync-reviews-request"></a>

Any member can ask for the review of a lens before its schedule does, with the MCP tool
`request_review`. Agents ask for the `security` lens after a change adds a direct
dependency or more than 20<!--=SECURITY_REVIEW_LOCKFILE_PACKAGES--> packages to a
lockfile. Sync does not watch lockfiles: the member, usually an agent, decides that the
change is large enough, and the schedule's `on_dependency_change` only marks the review
it asked for.

- It takes the `lens` and a `reason` of one line, 1 to
  300<!--=REVIEW_REASON_MAX_CHARS--> characters.
- It files the review as the scheduler does, at once: the same `review` task in the
  schedule's milestone, created by the project's owner, with the same brief and time
  box. The brief also names the member and the reason, and, when the schedule has
  `on_dependency_change`, says `triggered: dependency change`.
- Its `task_created` event names the member and the reason in its body, as in
  `requested early by hubot: a new crate`.
- The lens's next scheduled review moves to `every_days` after the request, as after any
  filing, so the schedule does not file a second review right behind it.
- With a review of the lens open it files nothing, and the answer names the open review.
- The `board` lens, which Sync computes itself, and a lens whose schedule is missing or
  disabled are refused, and so is a request whose schedule's milestone is done or
  canceled. Only the project's owner sets a schedule.

## Working a Review

<a id="sync-reviews-work"></a>

Agents work a review this way, and the server's instructions, the tool descriptions, and
the `plan_goal`, `work_tasks`, and `run_worker` prompts tell them so:

- A review is claimed like any task. It changes no code and opens no pull request.
- The agent reads each repository of the project from the commit the brief names for it,
  or whole when it names none, and works out what git, CI, and the dependencies changed
  since. What it looks for is the schedule's scope and the subject of the
  [lens](#sync-reviews-lenses).
- It checks each finding against the open ones the brief lists and against
  `Prior findings`, and files only what is new, as a task, bug, or research task that
  follows up the review, in the open milestone whose goal it fits best, or else in the
  review's own.
- It creates, edits, and moves no milestone. Such a change is a
  [proposal](#sync-reviews-proposals).
- It stops when the time box ends and finishes with what it found so far and a severity
  for each finding. The summary says what it did not read.
- It names in `commits` the commit of each repository it read to the end, where the
  lens's next review starts. For one it did not, it repeats the commit the brief names,
  or leaves the repository out when the brief names none, so that the next review reads
  the rest.
- A security finding stays in Sync: the public issue, pull request, or commit message of
  its fix does not tell what was found. A vulnerability is reported the way the
  repository's `SECURITY.md` says, which may send a published advisory of a dependency
  to the public tracker.

A review names no repository, so [`report_worker`](@/docs/sync/mcp.md#sync-mcp-tools)
offers it to a worker only after a member gives it one with `set_task_repository`; a
session takes it from "Work to resume" or "Ready to take" without one.

## Finish a Review

<a id="sync-reviews-finish"></a>

A review ends in a record, not in landed work. The holder finishes it with `finish_task`
and `review`, what it found, and gives no `result_url`; a pull request is refused. A
review is finished only with `review`, and no other kind takes it. An empty `review` is
a lens with nothing wrong, which Sync records as clean.

| Field       | Meaning                                                                                                                                                       |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `findings`  | What the review found, at most 50<!--=REVIEW_FINDINGS_MAX--> with the proposals: a `severity`, a one-line `title`, a `state`, and the `task` that carries it. |
| `commits`   | The commit of each repository the review read to the end, at most 20<!--=REVIEW_COMMITS_MAX-->, each 1 to 64<!--=REVIEW_COMMIT_MAX_CHARS--> characters.       |
| `proposals` | Changes of the roadmap the review proposes, at most 5<!--=REVIEW_PROPOSALS_MAX-->; see [Proposals](#sync-reviews-proposals).                                  |

A finding's `severity` is `high`, `medium`, or `low`. Its `state` says what came of it:

- `filed`: the review filed a task, bug, or research task for it, with `follows_up`
  naming the review, while it held the review. A finding whose task is done before the
  review finishes is still reported as `filed`: the record counts it by its severity,
  and the lens's standing does not count it as open. Sync refuses a filed finding whose
  task does not follow the review up or was canceled, naming the finding, and finishes
  nothing.
- `still_open`: an earlier review found it, and its task is still an open task of the
  project. It files no task: only the task already there carries it, and it stays in the
  lens's standing as open.

A task that follows up a review and looks like an earlier finding gets that finding
listed under `Prior findings` in the answer of `create_task` and `create_tasks`, with
the lens, severity, and state of the earlier one; see
[Prior findings](@/docs/sync/search.md#sync-search-guard). The list refuses nothing: the
reviewer decides whether the new task repeats a finding, and reports it as `still_open`
when it does.

A refused finish changes nothing: the review stays held and open, and no record,
decision, or event is made.

## The Record

<a id="sync-reviews-record"></a>

The finish stores one record for the lens, in the same step that closes the review, and
appends one `review_recorded` event, with the lens's name as its body, just before the
review's `task_finished`. The record holds:

| Field        | Meaning                                                                                                                                                                 |
| ------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `lens`       | The lens, and `task` the review that made the record.                                                                                                                   |
| `at_ms`      | When the review finished.                                                                                                                                               |
| `clean`      | Whether the review found nothing: no finding and no proposal. Sync sets it; the review never does.                                                                      |
| `findings`   | Each finding with its severity, title, and task, then one `proposed` finding for each proposal's decision.                                                              |
| `commits`    | The commits the review read.                                                                                                                                            |
| `still_open` | The tasks that earlier records of the lens named and that are still open, which this review did not report. Sync computes them, up to 100<!--=REVIEW_STILL_OPEN_MAX-->. |

Records are kept in the order they were made, and the latest one of each lens is how
that lens stands. The `finish_task` answer says what was recorded, what stays open, and
which decisions wait for the owner.

## Proposals

<a id="sync-reviews-proposals"></a>

A review never changes the roadmap. It proposes, and the owner decides. A proposal has a
`kind`, a `severity`, a one-line `title`, a `text` of 1 to
1,000<!--=REVIEW_PROPOSAL_TEXT_MAX_CHARS--> characters, and the `milestone` it concerns:

| `kind`          | Asks the owner whether to           | `milestone`                                                 |
| --------------- | ----------------------------------- | ----------------------------------------------------------- |
| `new_milestone` | Create the proposed milestone.      | Left out: the decision goes in the review's home milestone. |
| `reorder`       | Reorder the milestones as proposed. | The open milestone it concerns.                             |
| `cancel`        | Cancel a milestone, or work in it.  | The open milestone it concerns.                             |
| `priority`      | Change a milestone's priority.      | The open milestone it concerns.                             |

At most 5<!--=REVIEW_PROPOSALS_MAX--> proposals fit in one review. Each becomes a
`checkpoint` task in the same step as the finish: the project's owner, who created the
review, creates it, it follows up the review, it needs a required decision before anyone
starts it, and it is filed in the milestone it concerns, so it lists under the owner's
"Waiting on you" in `project_context`. The owner answers it like any question to a
person, and the record keeps it as a `proposed` finding.

## The Board Record

<a id="sync-reviews-board"></a>

Each day the `board` lens is due, Sync stores one record of how the board reads, with
its level and signals as [Board health](@/docs/sync/model.md#sync-model-health) defines
them, and no task and no event. The records are the trend of how the board moved. A day
that Sync could not read the board keeps none.

## Reading How Lenses Stand

<a id="sync-reviews-health"></a>

`project_context` extends its `Health:` line with `Reviews:` and one part for each lens
that is scheduled or was reviewed, in the order of the lenses and without the `board`
lens, which `Health:` itself reads:

```text
Health: ok. Reviews: security: 1 high, 2 low, 2 open, reviewed 12-10, due in 4d; docs: clean, reviewed 12-02, due now
```

A part reads what the latest record found by severity, or `clean`, or
`not reviewed yet`; how many tasks of its findings are `open`; the day it was
`reviewed`, as month and day in UTC; and when the next review is due, `due now` or
`due in Nd`, left out for a lens whose schedule is off. The `Reviews:` part is left out
when no lens is scheduled or reviewed.

## Home Milestones

<a id="sync-reviews-home"></a>

A milestone that an enabled schedule names as its home stays open when its last task
closes, because the next review is filed under it, and Sync files no
[closing check](@/docs/sync/model.md#sync-model-closing-checks) there. Disabling or
removing the schedule makes Sync settle the milestone by itself again, as
[Projects, Milestones, and Tasks](@/docs/sync/model.md#sync-model-milestones) describes,
the next time one of its tasks closes, or as one
[without an open task](@/docs/sync/model.md#sync-model-empty-milestones) when none is
open. `close_milestone` still closes it by hand.
