+++
title = "Project Health Review Schedules"
description = "How a Sync project keeps one review schedule for each lens of its health, who edits it, which cadences a project starts with, and why a milestone that holds reviews never closes by itself."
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

## Home Milestones

<a id="sync-reviews-home"></a>

A milestone that an enabled schedule names as its home stays open when its last task
closes, because the next review is filed under it. Disabling or removing the schedule
makes the milestone close by itself again, as
[Projects, Milestones, and Tasks](@/docs/sync/model.md#sync-model-milestones) describes,
the next time one of its tasks closes. `close_milestone` still closes it by hand.
