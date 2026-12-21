+++
title = "Project Health Review Schedules"
description = "How a Sync project keeps one review schedule for each lens of its health, who edits it, which cadences a project starts with, how Sync files a time-boxed review task with the changes since the last review, and why a milestone that holds reviews never closes by itself."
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

| Field                  | Meaning                                                                                              |
| ---------------------- | ---------------------------------------------------------------------------------------------------- |
| `lens`                 | The lens it is for; the project's key for the schedule.                                              |
| `enabled`              | Whether the lens is reviewed. A disabled schedule is kept and reviews nothing.                       |
| `every_days`           | Days between reviews, 1 to 180<!--=REVIEW_EVERY_DAYS_MAX-->, counted from the last review.           |
| `on_dependency_change` | Whether a large change of the project's dependencies makes a review due before its time.             |
| `time_box_hours`       | Whole hours a review may take, 1 to 40<!--=TIME_BOX_MAX_HOURS-->.                                    |
| `scope`                | What the review reads and looks for, up to 1,000<!--=REVIEW_SCOPE_MAX_CHARS--> characters, optional. |
| `milestone`            | The open milestone that holds the review tasks.                                                      |
| `next_due_at_ms`       | When the next review is due; empty until a review has been scheduled, which reads as due at once.    |
| `updated_by`           | The login of the account that last set it, and `updated_at_ms` says when.                            |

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
  schedule only moves on.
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
  that is past it is [told so](@/docs/sync/mcp.md#sync-mcp-tools) like a spike's.

The task's brief names the scope and the changes since the lens's last review, which
Sync reads from its own records, and stays within 4,000<!--=BRIEF_MAX_CHARS-->
characters:

- The scope of the schedule, then `since_seq=S`, the event the last finished review of
  the lens had reached, or 0 when it has none; `list_changes` with `after=S` reads
  everything since.
- The tasks done since, up to eight, with their result links, and how many there are,
  counting at least the latest 50.
- The spikes finished since and their outcomes.
- The bugs opened since that are still open.
- The standing decisions set or revoked, and the milestones created, moved, or canceled,
  listed while fewer than 500 events came since; beyond that the brief says so and
  leaves the rest to `list_changes`.

`get_task` shows a review's lens, the point it reads from (`since_seq` and the time),
and its time box. A review keeps its kind: `create_task`, `create_tasks`, and
`edit_task_kind` refuse `review`, and a review never becomes another kind; to drop one,
cancel it. `search_tasks` finds reviews with `kind` set to `review`.

## Home Milestones

<a id="sync-reviews-home"></a>

A milestone that an enabled schedule names as its home stays open when its last task
closes, because the next review is filed under it. Disabling or removing the schedule
makes the milestone close by itself again, as
[Projects, Milestones, and Tasks](@/docs/sync/model.md#sync-model-milestones) describes,
the next time one of its tasks closes. `close_milestone` still closes it by hand.
