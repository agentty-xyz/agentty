//! Pins the JSON of every value byte for byte, because a stored or served
//! answer embeds them, and the names of states and event kinds.

use serde_json::{Value, json};

use crate::health::BoardHealth;
use crate::human_input::{Kind, Level, Topic, When};
use crate::model::{
    Activity, ActivityCounts, Actor, Blocked, Board, ChainDependency, ChainStep, DayActivity,
    Event, EventKind, FinishedTask, ForecastLevel, ForecastRow, Holder, HumanInput,
    HumanInputRecorded, MemberRole, Milestone, MilestoneDetail, MilestoneStatus, MilestoneSummary,
    MilestoneTiming, OwnerQueueTask, Parallel, Project, ProjectStatus, Research, ResearchOutcome,
    Roadmap, RoadmapCounts, RoadmapLane, RoadmapScope, RoadmapTask, Spread, StandingDecision,
    StatusForecast, StatusMilestone, StatusTiming, Surprise, Task, TaskCounts, TaskDetail,
    TaskKind, TaskLink, TaskState, TaskSummary, Timing, TokenSummary, Wait, WaitedOn, WaveCounts,
    WaveWidth, WeekTiming,
};
use crate::review::{Lens, ReviewTask};
use crate::roadmap::RoadmapState;
use crate::usage::MilestoneUsage;

/// Result type for tests.
type TestResult = Result<(), serde_json::Error>;

fn actor() -> Actor {
    Actor {
        github_id: 1,
        github_login: "octocat".to_owned(),
    }
}

fn project() -> Project {
    Project {
        agents_decide: true,
        created_at_ms: 1_000,
        key: "acme".to_owned(),
        name: "Acme".to_owned(),
        repositories: vec!["acme/docs".to_owned()],
    }
}

fn holder() -> Holder {
    Holder {
        claimed_at_ms: 2_000,
        github_login: "octocat".to_owned(),
        last_activity_at_ms: 3_000,
        session: Some("api".to_owned()),
        worker: None,
        held_until_ms: None,
    }
}

fn block() -> Blocked {
    Blocked {
        reason: "the owner's decision".to_owned(),
        since_ms: 1_500,
        waits_on: Wait::Outside,
        check_at_ms: None,
    }
}

fn summary(number: u64, state: TaskState) -> TaskSummary {
    TaskSummary {
        research_outcome: None,
        time_box_ends_at_ms: None,
        human_input: None,
        human_input_recorded: None,
        blocked: None,
        broken: None,
        closed_at_ms: None,
        first_claimed_at_ms: None,
        kind: TaskKind::Task,
        link: None,
        follows_up: None,
        holder: None,
        milestone: 3,
        number,
        repository: None,
        state,
        title: format!("Task {number}"),
        updated_at_ms: 4_000,
        waits_on: None,
        waits_on_milestones: None,
    }
}

fn event() -> Event {
    Event {
        actor: "octocat".to_owned(),
        at_ms: 5_000,
        body: Some("Started".to_owned()),
        kind: EventKind::NoteAdded,
        milestone: None,
        seq: 7,
        session: None,
        task: Some(12),
    }
}

fn milestone() -> Milestone {
    Milestone {
        acceptance_criteria: Vec::new(),
        criteria_confirmed: false,
        closed_at_ms: None,
        created_at_ms: 1_000,
        created_by: "octocat".to_owned(),
        depends_on: vec![1, 2],
        first_claimed_at_ms: None,
        goal: "Customers sign in with a link.".to_owned(),
        number: 3,
        position: 1,
        status: MilestoneStatus::Open,
        title: "Passwordless sign-in".to_owned(),
        updated_at_ms: 2_000,
    }
}

fn milestone_json() -> Value {
    json!({
        "closed_at_ms": null, "created_at_ms": 1000, "created_by": "octocat",
        "depends_on": [1, 2], "goal": "Customers sign in with a link.", "number": 3, "position": 1,
        "status": "open", "title": "Passwordless sign-in", "updated_at_ms": 2000
    })
}

fn counts() -> TaskCounts {
    TaskCounts {
        canceled: 1,
        closed: 4,
        done: 3,
        in_progress: 2,
        stale: 1,
        unclaimed: 3,
    }
}

fn counts_json() -> Value {
    json!({
        "canceled": 1, "closed": 4, "done": 3, "in_progress": 2, "stale": 1, "unclaimed": 3
    })
}

#[test]
fn states_and_kinds_serialize_as_their_names() -> TestResult {
    // Arrange
    let states = [
        TaskState::Unclaimed,
        TaskState::InProgress,
        TaskState::Stale,
        TaskState::Done,
        TaskState::Canceled,
    ];
    let kinds = [
        EventKind::TaskCreated,
        EventKind::TaskClaimed,
        EventKind::ClaimTakenOver,
        EventKind::NoteAdded,
        EventKind::ClaimReleased,
        EventKind::TaskFinished,
        EventKind::TaskCanceled,
        EventKind::MilestoneCreated,
        EventKind::MilestoneEdited,
        EventKind::MilestoneMoved,
        EventKind::MilestoneUrgencyChanged,
        EventKind::MilestoneDependencyAdded,
        EventKind::MilestoneDependencyRemoved,
        EventKind::MilestoneDone,
        EventKind::MilestoneCanceled,
        EventKind::MilestoneReopened,
        EventKind::TaskMilestoneSet,
        EventKind::TaskMilestoneCleared,
        EventKind::TaskDependencyAdded,
        EventKind::TaskDependencyRemoved,
        EventKind::TaskLinkAdded,
        EventKind::TaskLinkRemoved,
        EventKind::TaskKindChanged,
        EventKind::TaskBlocked,
        EventKind::TaskUnblocked,
        EventKind::TaskEdited,
        EventKind::TaskRepositorySet,
        EventKind::TaskHumanInputSet,
        EventKind::HumanInputRecorded,
        EventKind::HumanInputWithdrawn,
        EventKind::ProjectRepositoryAdded,
        EventKind::ProjectRepositoryRemoved,
    ];
    let statuses = [
        MilestoneStatus::Open,
        MilestoneStatus::Done,
        MilestoneStatus::Canceled,
    ];

    // Act
    let state_json = serde_json::to_value(states)?;
    let kind_json = serde_json::to_value(kinds.to_vec())?;
    let status_json = serde_json::to_value(statuses)?;

    // Assert
    assert_eq!(
        state_json,
        json!(states.map(TaskState::as_str)),
        "serialized names match `as_str`"
    );
    assert_eq!(
        state_json,
        json!(["unclaimed", "in_progress", "stale", "done", "canceled"])
    );
    assert_eq!(kind_json, json!(kinds.map(EventKind::as_str).to_vec()));
    assert_eq!(
        kind_json,
        json!([
            "task_created",
            "task_claimed",
            "claim_taken_over",
            "note_added",
            "claim_released",
            "task_finished",
            "task_canceled",
            "milestone_created",
            "milestone_edited",
            "milestone_moved",
            "milestone_urgency_changed",
            "milestone_dependency_added",
            "milestone_dependency_removed",
            "milestone_done",
            "milestone_canceled",
            "milestone_reopened",
            "task_milestone_set",
            "task_milestone_cleared",
            "task_dependency_added",
            "task_dependency_removed",
            "task_link_added",
            "task_link_removed",
            "task_kind_changed",
            "task_blocked",
            "task_unblocked",
            "task_edited",
            "task_repository_set",
            "task_human_input_set",
            "human_input_recorded",
            "human_input_withdrawn",
            "project_repository_added",
            "project_repository_removed"
        ])
    );
    assert_eq!(status_json, json!(statuses.map(MilestoneStatus::as_str)));
    assert_eq!(status_json, json!(["open", "done", "canceled"]));

    Ok(())
}

#[test]
fn task_kinds_serialize_as_their_names() -> TestResult {
    // Arrange
    let task_kinds = [
        TaskKind::Task,
        TaskKind::Bug,
        TaskKind::Checkpoint,
        TaskKind::Research,
        TaskKind::Review,
    ];

    // Act
    let task_kind_json = serde_json::to_value(task_kinds)?;

    // Assert
    assert_eq!(task_kind_json, json!(task_kinds.map(TaskKind::as_str)));
    assert_eq!(
        task_kind_json,
        json!(["task", "bug", "checkpoint", "research", "review"])
    );

    Ok(())
}

fn project_json() -> Value {
    json!({
        "agents_decide": true,
        "created_at_ms": 1000,
        "key": "acme",
        "name": "Acme",
        "repositories": ["acme/docs"]
    })
}

#[test]
fn board_has_stable_json() -> TestResult {
    // Arrange
    let board = Board {
        closed: vec![summary(1, TaskState::Done)],
        events: vec![event()],
        in_progress: vec![TaskSummary {
            holder: Some(holder()),
            link: Some(TaskLink {
                label: None,
                target: "sync-links".to_owned(),
            }),
            milestone: 3,
            ..summary(2, TaskState::InProgress)
        }],
        latest_seq: 7,
        milestones: vec![MilestoneSummary {
            counts: counts(),
            milestone: milestone(),
        }],
        owner_queue: vec![OwnerQueueTask {
            holds_up: Some(2),
            task: TaskSummary {
                milestone: 3,
                ..summary(4, TaskState::Unclaimed)
            },
        }],
        owner_queue_more: 3,
        project: project(),
        unclaimed: vec![summary(3, TaskState::Unclaimed)],
    };

    // Act
    let board_json = serde_json::to_value(&board)?;

    // Assert
    assert_eq!(
        board_json,
        json!({
            "closed": [{
                "holder": null, "milestone": 3, "number": 1, "state": "done",
                "title": "Task 1", "updated_at_ms": 4000
            }],
            "events": [{
                "actor": "octocat", "at_ms": 5000, "body": "Started", "kind": "note_added",
                "milestone": null, "seq": 7, "session": null, "task": 12
            }],
            "in_progress": [{
                "holder": {
                    "claimed_at_ms": 2000, "github_login": "octocat",
                    "last_activity_at_ms": 3000, "session": "api"
                },
                "link": { "label": null, "target": "sync-links" },
                "milestone": 3, "number": 2, "state": "in_progress", "title": "Task 2",
                "updated_at_ms": 4000
            }],
            "latest_seq": 7,
            "milestones": [{ "counts": counts_json(), "milestone": milestone_json() }],
            "owner_queue": [{
                "holds_up": 2, "holder": null, "milestone": 3, "number": 4,
                "state": "unclaimed", "title": "Task 4", "updated_at_ms": 4000
            }],
            "owner_queue_more": 3,
            "project": project_json(),
            "unclaimed": [{
                "holder": null, "milestone": 3, "number": 3, "state": "unclaimed",
                "title": "Task 3", "updated_at_ms": 4000
            }]
        })
    );
    assert_eq!(serde_json::from_value::<Board>(board_json.clone())?, board);
    let mut older = board_json;
    older.as_object_mut().map(|board| {
        board.remove("owner_queue");
        board.remove("owner_queue_more")
    });
    let older = serde_json::from_value::<Board>(older)?;
    assert!(
        older.owner_queue.is_empty() && older.owner_queue_more == 0,
        "an older Sync's board parses without its owner queue"
    );

    Ok(())
}

#[test]
fn an_owner_queue_task_leaves_out_what_it_holds_up_when_no_dependency_was_read() -> TestResult {
    // Arrange
    let row = OwnerQueueTask {
        holds_up: None,
        task: summary(4, TaskState::Unclaimed),
    };

    // Act
    let json = serde_json::to_value(&row)?;

    // Assert
    assert_eq!(json.get("holds_up"), None);
    assert_eq!(serde_json::from_value::<OwnerQueueTask>(json)?, row);

    Ok(())
}

#[test]
fn a_holder_without_a_worker_serializes_as_before_and_one_with_a_worker_names_it() -> TestResult {
    // Arrange
    let without = holder();
    let with = Holder {
        worker: Some("studio".to_owned()),
        ..holder()
    };

    // Act
    let without_text = serde_json::to_string(&without)?;
    let with_json = serde_json::to_value(&with)?;

    // Assert
    assert_eq!(
        without_text,
        r#"{"claimed_at_ms":2000,"github_login":"octocat","last_activity_at_ms":3000,"session":"api"}"#
    );
    assert_eq!(serde_json::from_str::<Holder>(&without_text)?, without);
    assert_eq!(
        with_json,
        json!({
            "claimed_at_ms": 2000, "github_login": "octocat", "last_activity_at_ms": 3000,
            "session": "api", "worker": "studio"
        })
    );
    assert_eq!(serde_json::from_value::<Holder>(with_json)?, with);

    Ok(())
}

fn spread() -> Spread {
    Spread { median: 5, p90: 9 }
}

fn spread_json() -> Value {
    json!({ "median": 5, "p90": 9 })
}

/// The times of `tasks` tasks, with the cycle and waiting spreads when
/// `claimed`.
fn timing(tasks: u64, claimed: bool) -> Timing {
    Timing {
        blocked_ms: spread(),
        blocked_tasks: 1,
        churn: spread(),
        cycle_ms: claimed.then(spread),
        lead_ms: spread(),
        tasks,
        waiting_ms: claimed.then(spread),
    }
}

/// Returns task `number` in `state`, held by [`holder`].
fn held(number: u64, state: TaskState) -> TaskSummary {
    TaskSummary {
        holder: Some(holder()),
        ..summary(number, state)
    }
}

#[test]
fn project_status_has_stable_json() -> TestResult {
    // Arrange
    let status = ProjectStatus {
        open_bugs: Some(1),
        active: vec![held(3, TaskState::InProgress)],
        activity: Some(Activity {
            before: ActivityCounts {
                canceled: 1,
                created: 9,
                done: 4,
            },
            days: vec![DayActivity {
                counts: ActivityCounts {
                    created: 2,
                    done: 1,
                    ..ActivityCounts::default()
                },
                day_ms: 86_400_000,
            }],
            since_ms: 0,
        }),
        blocked: Some(Vec::new()),
        counts: counts(),
        finished: vec![FinishedTask {
            first_claimed_at_ms: None,
            closed_at_ms: 6_000,
            milestone: 3,
            number: 1,
            repository: Some("acme/app".to_owned()),
            result_url: Some("https://github.com/acme/docs/pull/1".to_owned()),
            title: "Task 1".to_owned(),
        }],
        milestones: vec![StatusMilestone {
            closed_at_ms: None,
            counts: counts(),
            goal_line: "Customers sign in with a link.".to_owned(),
            number: 3,
            status: MilestoneStatus::Open,
            title: "Passwordless sign-in".to_owned(),
        }],
        more_milestones: 4,
        project: project(),
        read_at_ms: 7_000,
        stale: vec![held(2, TaskState::Stale)],
        stale_after_ms: 14_400_000,
        timing: None,
        forecast: None,
        health: None,
    };

    // Act
    let status_json = serde_json::to_value(&status)?;

    // Assert
    let holder_json = json!({
        "claimed_at_ms": 2000, "github_login": "octocat", "last_activity_at_ms": 3000,
        "session": "api"
    });
    assert_eq!(
        status_json,
        json!({
            "active": [{
                "holder": holder_json, "milestone": 3, "number": 3, "state": "in_progress",
                "title": "Task 3", "updated_at_ms": 4000
            }],
            "activity": {
                "before": { "canceled": 1, "created": 9, "done": 4 },
                "days": [{ "canceled": 0, "created": 2, "day_ms": 86_400_000, "done": 1 }],
                "since_ms": 0
            },
            "blocked": [],
            "counts": counts_json(),
            "finished": [{
                "closed_at_ms": 6000, "milestone": 3, "number": 1,
                "repository": "acme/app",
                "result_url": "https://github.com/acme/docs/pull/1", "title": "Task 1"
            }],
            "milestones": [{
                "closed_at_ms": null, "counts": counts_json(),
                "goal_line": "Customers sign in with a link.", "number": 3, "status": "open",
                "title": "Passwordless sign-in"
            }],
            "more_milestones": 4,
            "open_bugs": 1,
            "project": {
                "agents_decide": true, "created_at_ms": 1000, "key": "acme", "name": "Acme",
                "repositories": ["acme/docs"]
            },
            "read_at_ms": 7000,
            "stale": [{
                "holder": holder_json, "milestone": 3, "number": 2, "state": "stale",
                "title": "Task 2", "updated_at_ms": 4000
            }],
            "stale_after_ms": 14_400_000, "timing": null, "forecast": null
        })
    );
    assert_eq!(
        serde_json::from_value::<ProjectStatus>(status_json)?,
        status
    );

    Ok(())
}

#[test]
fn a_status_with_health_names_it_and_one_without_leaves_it_out() -> TestResult {
    // Arrange
    let quiet: ProjectStatus = serde_json::from_value(json!({
        "active": [], "counts": counts_json(), "finished": [], "milestones": [],
        "more_milestones": 0,
        "project": {
            "agents_decide": true, "created_at_ms": 1000, "key": "acme", "name": "Acme",
            "repositories": []
        },
        "read_at_ms": 7000, "stale": [], "stale_after_ms": 14_400_000
    }))?;
    let with_health = ProjectStatus {
        health: Some(BoardHealth::default()),
        ..quiet.clone()
    };

    // Act
    let quiet_json = serde_json::to_value(&quiet)?;
    let health_json = serde_json::to_value(&with_health)?;

    // Assert
    assert_eq!(quiet.health, None);
    assert!(quiet_json.get("health").is_none());
    assert_eq!(
        health_json["health"],
        serde_json::to_value(BoardHealth::default())?
    );
    assert_eq!(
        serde_json::from_value::<ProjectStatus>(health_json)?,
        with_health
    );

    Ok(())
}

#[test]
fn a_status_timing_has_stable_json() -> TestResult {
    // Arrange
    let timing_of_week = StatusTiming {
        milestones: vec![MilestoneTiming {
            milestone: 3,
            timing: timing(2, true),
        }],
        project: Some(timing(2, true)),
        weeks: vec![WeekTiming {
            timing: timing(1, false),
            week_ms: 604_800_000,
        }],
    };
    let claimed = json!({
        "tasks": 2, "blocked_ms": spread_json(), "blocked_tasks": 1,
        "churn": spread_json(), "cycle_ms": spread_json(), "lead_ms": spread_json(),
        "waiting_ms": spread_json()
    });

    // Act
    let timing_json = serde_json::to_value(&timing_of_week)?;

    // Assert
    assert_eq!(
        timing_json,
        json!({
            "milestones": [{
                "milestone": 3, "tasks": 2, "blocked_ms": spread_json(), "blocked_tasks": 1,
                "churn": spread_json(), "cycle_ms": spread_json(), "lead_ms": spread_json(),
                "waiting_ms": spread_json()
            }],
            "project": claimed,
            "weeks": [{
                "week_ms": 604_800_000, "tasks": 1, "blocked_ms": spread_json(),
                "blocked_tasks": 1, "churn": spread_json(), "lead_ms": spread_json()
            }]
        })
    );
    assert_eq!(
        serde_json::from_value::<StatusTiming>(timing_json)?,
        timing_of_week
    );
    let empty = serde_json::to_value(StatusTiming::default())?;
    assert_eq!(empty, json!({ "milestones": [], "weeks": [] }));

    Ok(())
}

#[test]
fn a_status_forecast_has_stable_json() -> TestResult {
    // Arrange
    let forecast = StatusForecast {
        levels: vec![
            ForecastRow {
                answered: 1,
                blocked: 2,
                level: ForecastLevel::Required,
                median_blocked_ms: Some(3_600_000),
                tasks: 3,
            },
            ForecastRow {
                answered: 0,
                blocked: 0,
                level: ForecastLevel::Unset,
                median_blocked_ms: None,
                tasks: 1,
            },
        ],
        surprises: vec![
            Surprise {
                blocked_ms: 7_200_000,
                closed_at_ms: 9_000,
                level: ForecastLevel::None,
                milestone: Some(3),
                number: 12,
                title: "Task 12".to_owned(),
            },
            Surprise {
                blocked_ms: 1,
                closed_at_ms: 8_000,
                level: ForecastLevel::Unset,
                milestone: None,
                number: 11,
                title: "Task 11".to_owned(),
            },
        ],
    };

    // Act
    let forecast_json = serde_json::to_value(&forecast)?;

    // Assert
    assert_eq!(
        forecast_json,
        json!({
            "levels": [
                { "answered": 1, "blocked": 2, "level": "required",
                  "median_blocked_ms": 3_600_000, "tasks": 3 },
                { "answered": 0, "blocked": 0, "level": "unset", "tasks": 1 }
            ],
            "surprises": [
                { "blocked_ms": 7_200_000, "closed_at_ms": 9000, "level": "none",
                  "milestone": 3, "number": 12, "title": "Task 12" },
                { "blocked_ms": 1, "closed_at_ms": 8000, "level": "unset",
                  "number": 11, "title": "Task 11" }
            ]
        })
    );
    assert_eq!(
        serde_json::from_value::<StatusForecast>(forecast_json)?,
        forecast
    );
    assert_eq!(
        serde_json::to_value(StatusForecast::default())?,
        json!({ "levels": [], "surprises": [] })
    );

    Ok(())
}

#[test]
fn a_status_without_the_history_still_reads() -> TestResult {
    // Arrange: a status as a Sync older than the history answers it.
    let older = json!({
        "active": [], "counts": counts_json(), "finished": [], "milestones": [],
        "more_milestones": 0, "project": project(), "read_at_ms": 7000, "stale": [],
        "stale_after_ms": 14_400_000
    });

    // Act
    let status: ProjectStatus = serde_json::from_value(older)?;

    // Assert
    assert_eq!(status.activity, None);
    assert_eq!(status.blocked, None, "an older Sync has no blocked list");
    assert_eq!(status.timing, None, "an older Sync has no task times");
    assert_eq!(status.forecast, None, "an older Sync has no calibration");

    Ok(())
}

#[test]
fn a_status_lists_its_blocked_tasks_with_their_reason() -> TestResult {
    // Arrange
    let listed = TaskSummary {
        blocked: Some(block()),
        ..summary(4, TaskState::Unclaimed)
    };

    // Act
    let listed_json = serde_json::to_value(&listed)?;

    // Assert
    assert_eq!(
        listed_json,
        json!({
            "blocked": { "reason": "the owner's decision", "since_ms": 1500 }, "holder": null,
            "milestone": 3, "number": 4, "state": "unclaimed", "title": "Task 4",
            "updated_at_ms": 4000
        })
    );
    assert_eq!(serde_json::from_value::<TaskSummary>(listed_json)?, listed);

    Ok(())
}

/// Returns the done task #12 `Add search` under M3, which depends on #3
/// and #5 and follows up #9.
fn done_task() -> Task {
    Task {
        review: None,
        research: None,
        research_outcome: None,
        human_input: None,
        human_input_recorded: None,
        acceptance_criteria: Vec::new(),
        criteria_confirmed: false,
        blocked: None,
        found_in: None,
        kind: TaskKind::Task,
        links: Some(vec![TaskLink {
            label: Some("pull request".to_owned()),
            target: "https://github.com/acme/docs/pull/1".to_owned(),
        }]),
        brief: "Goal".to_owned(),
        closed_at_ms: Some(6_000),
        created_at_ms: 1_000,
        created_by: "octocat".to_owned(),
        depends_on: Some(vec![3, 5]),
        first_claimed_at_ms: None,
        follows_up: Some(9),
        milestone: 3,
        number: 12,
        repository: None,
        result_url: Some("https://github.com/acme/docs/pull/1".to_owned()),
        state: TaskState::Done,
        summary: Some("Added search".to_owned()),
        title: "Add search".to_owned(),
        updated_at_ms: 6_000,
        waits_on_milestones: None,
    }
}

#[test]
fn task_detail_has_stable_json() -> TestResult {
    // Arrange
    let detail = TaskDetail {
        dependencies: Some(vec![
            summary(3, TaskState::Done),
            summary(5, TaskState::Unclaimed),
        ]),
        dependents: Some(vec![summary(20, TaskState::Unclaimed)]),
        events: vec![event()],
        follow_ups: Some(vec![TaskSummary {
            follows_up: Some(12),
            ..summary(14, TaskState::Unclaimed)
        }]),
        follows_up: Some(summary(9, TaskState::Canceled)),
        holder: None,
        milestone: milestone(),
        more_dependents: 7,
        more_follow_ups: 2,
        task: done_task(),
        usage: None,
    };

    // Act
    let detail_json = serde_json::to_value(&detail)?;

    // Assert
    assert_eq!(
        detail_json["task"],
        json!({
            "brief": "Goal", "closed_at_ms": 6000, "created_at_ms": 1000, "created_by": "octocat",
            "depends_on": [3, 5], "follows_up": 9,
            "links": [{
                "label": "pull request", "target": "https://github.com/acme/docs/pull/1"
            }],
            "milestone": 3, "number": 12,
            "result_url": "https://github.com/acme/docs/pull/1",
            "state": "done", "summary": "Added search", "title": "Add search", "updated_at_ms": 6000
        })
    );
    assert_eq!(detail_json["holder"], Value::Null);
    assert_eq!(
        detail_json["follows_up"],
        json!({
            "holder": null, "milestone": 3, "number": 9, "state": "canceled", "title": "Task 9", "updated_at_ms": 4000
        })
    );
    assert_eq!(detail_json["follow_ups"][0]["number"], 14);
    assert_eq!(detail_json["follow_ups"][0]["follows_up"], 12);
    assert_eq!(detail_json["more_follow_ups"], 2);
    assert_eq!(detail_json["dependencies"][0]["number"], 3);
    assert_eq!(detail_json["dependencies"][1]["number"], 5);
    assert_eq!(detail_json["dependents"][0]["number"], 20);
    assert_eq!(detail_json["more_dependents"], 7);
    assert_eq!(detail_json["milestone"], milestone_json());
    assert_eq!(detail_json["events"][0]["seq"], 7);
    let mut older = detail_json.clone();
    for field in [
        "dependencies",
        "dependents",
        "follow_ups",
        "follows_up",
        "more_dependents",
        "more_follow_ups",
    ] {
        older.as_object_mut().map(|object| object.remove(field));
    }
    for field in ["follows_up", "links"] {
        older["task"].as_object_mut().map(|task| task.remove(field));
    }
    let older: TaskDetail = serde_json::from_value(older)?;
    assert_eq!(
        (
            older.dependencies,
            older.dependents,
            older.follow_ups,
            older.follows_up,
            older.more_dependents,
            older.more_follow_ups,
            older.task.follows_up,
            older.task.links
        ),
        (None, None, None, None, 0, 0, None, None),
        "an older Sync's answer parses without them"
    );
    assert_eq!(serde_json::from_value::<TaskDetail>(detail_json)?, detail);

    Ok(())
}

#[test]
fn counts_add_up_held_open_and_total_tasks() {
    // Arrange
    let counts = counts();

    // Act
    let (held, open, total) = (counts.held(), counts.open(), counts.total());

    // Assert
    assert_eq!((held, open, total), (3, 6, 10));
}

#[test]
fn a_milestone_detail_has_stable_json() -> TestResult {
    // Arrange
    let detail = MilestoneDetail {
        counts: counts(),
        dependencies: Vec::new(),
        dependents: vec![milestone()],
        events: vec![Event {
            kind: EventKind::MilestoneCreated,
            milestone: Some(3),
            task: None,
            ..event()
        }],
        milestone: milestone(),
        more_tasks: 4,
        tasks: vec![TaskSummary {
            milestone: 3,
            ..summary(12, TaskState::Unclaimed)
        }],
        usage: Some(MilestoneUsage::of(5, [])),
    };

    // Act
    let detail_json = serde_json::to_value(&detail)?;
    let mut older = detail_json.clone();
    older
        .as_object_mut()
        .and_then(|fields| fields.remove("usage"));

    // Assert
    assert_eq!(
        detail_json,
        json!({
            "counts": counts_json(),
            "dependencies": [],
            "dependents": [milestone_json()],
            "events": [{
                "actor": "octocat", "at_ms": 5000, "body": "Started", "kind": "milestone_created",
                "milestone": 3, "seq": 7, "session": null, "task": null
            }],
            "milestone": milestone_json(),
            "more_tasks": 4,
            "tasks": [{
                "holder": null, "milestone": 3, "number": 12, "state": "unclaimed",
                "title": "Task 12", "updated_at_ms": 4000
            }],
            "usage": { "tasks": 5 }
        })
    );
    assert_eq!(
        serde_json::from_value::<MilestoneDetail>(detail_json)?,
        detail
    );
    assert_eq!(
        serde_json::from_value::<MilestoneDetail>(older)?,
        MilestoneDetail {
            usage: None,
            ..detail
        }
    );

    Ok(())
}

#[test]
fn a_summary_without_a_milestone_does_not_read() -> TestResult {
    // Arrange
    let mut summary = serde_json::to_value(summary(1, TaskState::Unclaimed))?;
    let summary_null = {
        let mut value = summary.clone();
        value["milestone"] = Value::Null;
        value
    };
    summary
        .as_object_mut()
        .map(|fields| fields.remove("milestone"));

    // Act
    let results = [
        serde_json::from_value::<TaskSummary>(summary).is_err(),
        serde_json::from_value::<TaskSummary>(summary_null).is_err(),
    ];

    // Assert
    assert_eq!(results, [true; 2]);

    Ok(())
}

#[test]
fn a_task_names_its_repository_only_when_it_has_one() -> TestResult {
    // Arrange
    let named = Task {
        repository: Some("acme/app".to_owned()),
        ..whole_task()
    };
    let named_summary = TaskSummary {
        repository: Some("acme/app".to_owned()),
        ..summary(12, TaskState::Unclaimed)
    };

    // Act
    let named_json = serde_json::to_value(&named)?;
    let plain_json = serde_json::to_value(whole_task())?;
    let summary_json = serde_json::to_value(&named_summary)?;
    let plain_summary_json = serde_json::to_value(summary(12, TaskState::Unclaimed))?;

    // Assert
    assert_eq!(named_json["repository"], json!("acme/app"));
    assert_eq!(plain_json.get("repository"), None);
    assert_eq!(summary_json["repository"], json!("acme/app"));
    assert_eq!(plain_summary_json.get("repository"), None);
    assert_eq!(serde_json::from_value::<Task>(named_json)?, named);
    assert_eq!(
        serde_json::from_value::<TaskSummary>(summary_json)?,
        named_summary
    );

    Ok(())
}

fn whole_task() -> Task {
    Task {
        review: None,
        research: None,
        research_outcome: None,
        human_input: None,
        human_input_recorded: None,
        acceptance_criteria: Vec::new(),
        criteria_confirmed: false,
        blocked: None,
        brief: String::new(),
        closed_at_ms: None,
        created_at_ms: 1_000,
        created_by: "octocat".to_owned(),
        depends_on: None,
        first_claimed_at_ms: None,
        follows_up: None,
        found_in: None,
        kind: TaskKind::Task,
        links: None,
        milestone: 3,
        number: 13,
        repository: None,
        result_url: None,
        state: TaskState::Unclaimed,
        summary: None,
        title: "Task 13".to_owned(),
        updated_at_ms: 1_000,
        waits_on_milestones: None,
    }
}

#[test]
fn a_summary_says_what_it_waits_on_only_where_a_read_answers_it() -> TestResult {
    // Arrange
    let waiting = TaskSummary {
        broken: Some(vec![4]),
        waits_on: Some(Vec::new()),
        ..summary(12, TaskState::Unclaimed)
    };

    // Act
    let waiting_json = serde_json::to_value(&waiting)?;
    let plain_json = serde_json::to_value(summary(12, TaskState::Unclaimed))?;

    // Assert
    assert_eq!(waiting_json["broken"], json!([4]));
    assert_eq!(waiting_json["waits_on"], json!([]));
    assert_eq!(plain_json.get("broken"), None);
    assert_eq!(plain_json.get("waits_on"), None);
    assert_eq!(
        serde_json::from_value::<TaskSummary>(waiting_json)?,
        waiting
    );
    assert_eq!(
        serde_json::from_value::<TaskSummary>(plain_json)?.waits_on,
        None
    );

    Ok(())
}

/// The counts of a project with one unclaimed task.
fn one_unclaimed() -> TaskCounts {
    TaskCounts {
        unclaimed: 1,
        ..TaskCounts::default()
    }
}

/// Returns a blocked bug of milestone 3 that waits on #7 and M2, against
/// the milestones on #7.
fn blocked_roadmap_task() -> RoadmapTask {
    RoadmapTask {
        against: vec![7],
        blocked: Some(block()),
        broken: vec![4],
        depends_on: vec![4, 7],
        holder: Some(holder()),
        holds_up: 3,
        implied: vec![7],
        kind: TaskKind::Bug,
        link: Some(TaskLink {
            label: Some("branch".to_owned()),
            target: "sync-search".to_owned(),
        }),
        milestone: 3,
        number: 12,
        outside: false,
        repository: Some("acme/app".to_owned()),
        state: RoadmapState::Blocked,
        title: "Add search".to_owned(),
        waits_on: vec![7],
        waits_on_milestones: vec![2],
        wave: Some(1),
    }
}

#[test]
fn a_roadmap_has_stable_json() -> TestResult {
    // Arrange
    let waiting = RoadmapCounts {
        waiting: 1,
        ..RoadmapCounts::default()
    };
    let roadmap = Roadmap {
        chain: vec![ChainStep {
            kind: TaskKind::Task,
            milestone: 3,
            number: 7,
            state: RoadmapState::InProgress,
            wave: 0,
        }],
        chain_length: 2,
        chain_passes_checkpoint: true,
        checkpoints: 1,
        counts: Some(waiting),
        done_shown: true,
        lanes: vec![RoadmapLane {
            counts: Some(waiting),
            depends_on: vec![2],
            milestone: 3,
            position: 1,
            states: one_unclaimed(),
            status: MilestoneStatus::Open,
            title: "Roadmap".to_owned(),
            waves: vec![WaveCounts {
                counts: waiting,
                wave: 1,
            }],
        }],
        more_lanes: 0,
        more_tasks: 2,
        overflow: false,
        parallel: None,
        project: project(),
        read_at_ms: 9_000,
        scope: RoadmapScope::Milestone(3),
        stale_after_ms: 4_000,
        states: one_unclaimed(),
        tasks: vec![blocked_roadmap_task()],
        waves: 2,
    };

    // Act
    let roadmap_json = serde_json::to_value(&roadmap)?;

    // Assert
    let counts_json = json!({
        "blocked": 0, "canceled": 0, "done": 0, "in_progress": 0, "ready": 0, "stale": 0,
        "waiting": 1
    });
    let states_json = json!({
        "canceled": 0, "closed": 0, "done": 0, "in_progress": 0, "stale": 0, "unclaimed": 1
    });
    assert_eq!(
        roadmap_json,
        json!({
            "chain": [{ "milestone": 3, "number": 7, "state": "in_progress", "wave": 0 }],
            "chain_length": 2, "chain_passes_checkpoint": true, "checkpoints": 1,
            "counts": counts_json, "done_shown": true,
            "lanes": [{
                "counts": counts_json, "depends_on": [2], "milestone": 3, "position": 1,
                "states": states_json, "status": "open", "title": "Roadmap",
                "waves": [{ "counts": counts_json, "wave": 1 }]
            }],
            "more_lanes": 0, "more_tasks": 2, "overflow": false,
            "parallel": null,
            "project": {
                "agents_decide": true, "created_at_ms": 1000, "key": "acme", "name": "Acme",
                "repositories": ["acme/docs"]
            },
            "read_at_ms": 9000, "scope": { "milestone": 3 }, "stale_after_ms": 4000,
            "states": states_json,
            "tasks": [{
                "against": [7],
                "blocked": { "reason": "the owner's decision", "since_ms": 1500 },
                "broken": [4], "depends_on": [4, 7],
                "holder": {
                    "claimed_at_ms": 2000, "github_login": "octocat", "last_activity_at_ms": 3000,
                    "session": "api"
                },
                "holds_up": 3, "implied": [7], "kind": "bug",
                "link": { "label": "branch", "target": "sync-search" },
                "milestone": 3, "number": 12, "outside": false,
                "repository": "acme/app", "state": "blocked",
                "title": "Add search", "waits_on": [7], "waits_on_milestones": [2], "wave": 1
            }],
            "waves": 2
        })
    );
    assert_eq!(serde_json::from_value::<Roadmap>(roadmap_json)?, roadmap);

    Ok(())
}

#[test]
fn roadmap_figures_have_stable_json() -> TestResult {
    // Arrange
    let parallel = Parallel {
        chain_length: 2,
        chain_ties: false,
        most_waited_on: vec![WaitedOn {
            holds_up: 1,
            number: 7,
        }],
        open: 2,
        ready: 0,
        sets_chain: vec![ChainDependency {
            depends_on: 7,
            length_without: 1,
            task: 12,
        }],
        wave_widths: vec![
            WaveWidth { tasks: 1, wave: 0 },
            WaveWidth { tasks: 1, wave: 1 },
        ],
        widest_wave: Some(WaveWidth { tasks: 1, wave: 0 }),
    };

    // Act
    let parallel_json = serde_json::to_string(&parallel)?;

    // Assert
    assert_eq!(
        parallel_json,
        concat!(
            r#"{"chain_length":2,"chain_ties":false,"#,
            r#""most_waited_on":[{"holds_up":1,"number":7}],"open":2,"ready":0,"#,
            r#""sets_chain":[{"depends_on":7,"length_without":1,"task":12}],"#,
            r#""wave_widths":[{"tasks":1,"wave":0},{"tasks":1,"wave":1}],"#,
            r#""widest_wave":{"tasks":1,"wave":0}}"#
        )
    );
    assert_eq!(serde_json::from_str::<Parallel>(&parallel_json)?, parallel);

    Ok(())
}

#[test]
fn roadmap_scopes_serialize_by_name_and_an_older_roadmap_has_no_chain() -> TestResult {
    // Arrange
    let scopes = [RoadmapScope::All, RoadmapScope::Milestone(3)];
    let older = json!({
        "counts": null, "lanes": [], "more_lanes": 0, "more_tasks": 0, "overflow": true,
        "project": project(), "read_at_ms": 9000, "scope": "all", "stale_after_ms": 4000,
        "states": TaskCounts::default(), "tasks": [{
            "broken": [], "depends_on": [], "holder": null, "milestone": 3, "number": 1,
            "outside": false, "state": "ready", "title": "One", "waits_on": [], "wave": 0
        }],
        "waves": 1
    });

    // Act
    let scopes_json = serde_json::to_value(scopes)?;
    let older: Roadmap = serde_json::from_value(older)?;

    // Assert
    assert_eq!(scopes_json, json!(["all", { "milestone": 3 }]));
    assert_eq!(older.chain, []);
    assert_eq!(older.chain_length, 0);
    assert!(!older.done_shown);
    assert_eq!(older.parallel, None);
    assert_eq!(older.tasks[0].holds_up, 0);
    assert_eq!(older.tasks[0].implied, Vec::<u64>::new());

    Ok(())
}

#[test]
fn answers_without_the_dependency_fields_still_read() -> TestResult {
    // Arrange: a board and a task as a Sync without
    // dependencies answered them, which a newer reader meets while it
    // deploys first.
    let board = json!({
        "closed": [], "events": [{
            "actor": "octocat", "at_ms": 5000, "body": null, "kind": "task_created",
            "seq": 1, "session": null, "task": 12
        }],
        "in_progress": [], "latest_seq": 1, "milestones": [],
        "project": { "created_at_ms": 1000, "key": "acme", "name": "Acme", "repository": null },
        "unclaimed": [{
            "holder": null, "milestone": 3, "number": 12, "state": "unclaimed", "title": "Task 12",
            "updated_at_ms": 4000
        }]
    });
    let detail = json!({
        "children": [], "events": [], "holder": null, "milestone": milestone_json(),
        "parent": null,
        "task": {
            "brief": "", "closed_at_ms": null, "created_at_ms": 1000, "created_by": "octocat",
            "milestone": 3, "number": 12, "parent": null, "result_url": null, "state": "unclaimed",
            "summary": null, "title": "Task 12", "updated_at_ms": 4000
        }
    });

    // Act
    let board: Board = serde_json::from_value(board)?;
    let detail: TaskDetail = serde_json::from_value(detail)?;

    // Assert
    assert_eq!(board.milestones, []);
    assert_eq!(board.unclaimed[0].milestone, 3);
    assert_eq!(board.events[0].milestone, None);
    assert_eq!(board.project.repositories, Vec::<String>::new());
    assert_eq!(board.unclaimed[0].repository, None);
    assert_eq!(detail.task.repository, None);
    assert_eq!(detail.milestone, milestone());
    assert_eq!(detail.task.milestone, 3);
    assert_eq!(
        detail.task.depends_on, None,
        "an older Sync has no dependencies"
    );

    Ok(())
}

#[test]
fn a_chain_step_names_its_kind_unless_it_is_a_task() -> TestResult {
    // Arrange
    let step = ChainStep {
        kind: TaskKind::Checkpoint,
        milestone: 3,
        number: 12,
        state: RoadmapState::Waiting,
        wave: 1,
    };
    let older = json!({ "milestone": 3, "number": 12, "state": "waiting", "wave": 1 });

    // Act
    let step_json = serde_json::to_value(step)?;
    let from_older: ChainStep = serde_json::from_value(older)?;

    // Assert
    assert_eq!(
        step_json,
        json!({ "kind": "checkpoint", "milestone": 3, "number": 12, "state": "waiting", "wave": 1 })
    );
    assert_eq!(from_older.kind, TaskKind::Task);
    Ok(())
}

#[test]
fn an_answer_of_a_sync_older_than_milestone_dependencies_reads_none() -> TestResult {
    // Arrange
    let mut milestone_value = serde_json::to_value(milestone())?;
    let detail_value = json!({
        "counts": counts_json(), "events": [], "milestone": milestone_json(),
        "more_tasks": 0, "tasks": []
    });
    let lane_value = json!({
        "counts": null, "milestone": 3,
        "states": {
            "canceled": 0, "closed": 0, "done": 0, "in_progress": 0, "stale": 0, "unclaimed": 1
        },
        "status": "open", "title": "Roadmap", "waves": []
    });
    let task_value = json!({
        "broken": [], "depends_on": [], "holder": null, "milestone": 3, "number": 12,
        "outside": false, "state": "ready", "title": "Add search", "waits_on": [], "wave": 0
    });
    let summary_value = json!({
        "holder": null, "milestone": 3, "number": 12, "state": "unclaimed",
        "title": "Task 12", "updated_at_ms": 4000, "waits_on": []
    });
    milestone_value
        .as_object_mut()
        .expect("an object")
        .remove("depends_on")
        .expect("the dependencies");

    // Act
    let read_milestone = serde_json::from_value::<Milestone>(milestone_value)?;
    let read_detail = serde_json::from_value::<MilestoneDetail>(detail_value)?;
    let read_lane = serde_json::from_value::<RoadmapLane>(lane_value)?;
    let read_task = serde_json::from_value::<RoadmapTask>(task_value)?;
    let read_summary = serde_json::from_value::<TaskSummary>(summary_value)?;

    // Assert
    assert_eq!(read_milestone.depends_on.len(), 0);
    assert_eq!(read_detail.dependencies.len(), 0);
    assert_eq!(read_detail.dependents.len(), 0);
    assert_eq!(read_lane.depends_on.len(), 0);
    assert_eq!(read_task.against.len(), 0);
    assert_eq!(read_task.waits_on_milestones.len(), 0);
    assert_eq!(read_summary.waits_on_milestones, None);

    Ok(())
}

#[test]
fn acceptance_criteria_are_left_out_when_empty_and_read_as_none_when_missing() -> TestResult {
    // Arrange
    let criteria = vec!["Tests pass".to_owned(), "Docs match".to_owned()];
    let mut task = done_task();
    task.acceptance_criteria.clone_from(&criteria);
    task.criteria_confirmed = true;
    let mut confirmed = milestone();
    confirmed.acceptance_criteria.clone_from(&criteria);
    confirmed.criteria_confirmed = true;

    // Act
    let plain_task = serde_json::to_value(done_task())?;
    let plain_milestone = serde_json::to_value(milestone())?;
    let listed_task = serde_json::to_value(&task)?;
    let listed_milestone = serde_json::to_value(&confirmed)?;
    let old_task: Task = serde_json::from_value(plain_task.clone())?;
    let old_milestone: Milestone = serde_json::from_value(plain_milestone.clone())?;

    // Assert
    for plain in [&plain_task, &plain_milestone] {
        assert!(plain.get("acceptance_criteria").is_none(), "{plain}");
        assert!(plain.get("criteria_confirmed").is_none(), "{plain}");
    }
    for listed in [&listed_task, &listed_milestone] {
        assert_eq!(listed["acceptance_criteria"], json!(criteria));
        assert_eq!(listed["criteria_confirmed"], json!(true));
    }
    assert_eq!(serde_json::from_value::<Task>(listed_task)?, task);
    assert_eq!(
        serde_json::from_value::<Milestone>(listed_milestone)?,
        confirmed
    );
    assert_eq!(old_task, done_task());
    assert_eq!(old_milestone, milestone());

    Ok(())
}

#[test]
fn work_times_are_left_out_when_unknown_and_read_as_none_when_missing() -> TestResult {
    // Arrange
    let mut task = done_task();
    task.first_claimed_at_ms = Some(2_000);
    let mut claimed = milestone();
    claimed.first_claimed_at_ms = Some(2_000);
    let mut listed = summary(12, TaskState::Done);
    listed.first_claimed_at_ms = Some(2_000);
    listed.closed_at_ms = Some(6_000);

    // Act
    let plain = [
        serde_json::to_value(done_task())?,
        serde_json::to_value(milestone())?,
        serde_json::to_value(summary(12, TaskState::Unclaimed))?,
    ];
    let known = [
        serde_json::to_value(&task)?,
        serde_json::to_value(&claimed)?,
        serde_json::to_value(&listed)?,
    ];

    // Assert
    for value in &plain {
        assert!(value.get("first_claimed_at_ms").is_none(), "{value}");
    }
    assert!(plain[2].get("closed_at_ms").is_none(), "{}", plain[2]);
    for value in &known {
        assert_eq!(value["first_claimed_at_ms"], json!(2_000));
    }
    assert_eq!(known[2]["closed_at_ms"], json!(6_000));
    assert_eq!(serde_json::from_value::<Task>(known[0].clone())?, task);
    assert_eq!(
        serde_json::from_value::<Milestone>(known[1].clone())?,
        claimed
    );
    assert_eq!(
        serde_json::from_value::<TaskSummary>(known[2].clone())?,
        listed
    );
    assert_eq!(
        serde_json::from_value::<Task>(plain[0].clone())?,
        done_task()
    );

    Ok(())
}

#[test]
fn a_task_carries_its_forecast_and_recorded_input_only_when_it_has_them() -> TestResult {
    // Arrange
    let forecast = HumanInput {
        topic: None,
        kind: Some(Kind::Decision),
        level: Level::Required,
        set_at_ms: 2_000,
        what: Some("pick the model".to_owned()),
        when: Some(When::BeforeStart),
    };
    let recorded = HumanInputRecorded {
        at_ms: 3_000,
        by: "octocat".to_owned(),
        text: "Use **Opus**".to_owned(),
        topic: None,
    };
    let none = HumanInput {
        topic: None,
        kind: None,
        level: Level::None,
        set_at_ms: 2_000,
        what: None,
        when: None,
    };
    let task = Task {
        human_input: Some(forecast.clone()),
        human_input_recorded: Some(recorded.clone()),
        ..whole_task()
    };
    let quiet = Task {
        human_input: Some(none),
        ..whole_task()
    };
    let listed = TaskSummary {
        human_input: Some(forecast),
        human_input_recorded: Some(recorded),
        ..summary(13, TaskState::Unclaimed)
    };

    // Act
    let task_json = serde_json::to_value(&task)?;
    let quiet_json = serde_json::to_value(&quiet)?;
    let plain_json = serde_json::to_value(whole_task())?;
    let listed_json = serde_json::to_value(&listed)?;
    let older = serde_json::from_value::<Task>(plain_json.clone())?;

    // Assert
    let forecast_json = json!({
        "kind": "decision",
        "level": "required",
        "set_at_ms": 2_000,
        "what": "pick the model",
        "when": "before_start",
    });
    let recorded_json = json!({ "at_ms": 3_000, "by": "octocat", "text": "Use **Opus**" });
    assert_eq!(task_json["human_input"], forecast_json);
    assert_eq!(task_json["human_input_recorded"], recorded_json);
    assert_eq!(
        quiet_json["human_input"],
        json!({ "level": "none", "set_at_ms": 2_000 })
    );
    assert_eq!(quiet_json.get("human_input_recorded"), None);
    assert_eq!(plain_json.get("human_input"), None);
    assert_eq!(plain_json.get("human_input_recorded"), None);
    assert_eq!(listed_json["human_input"], forecast_json);
    assert_eq!(listed_json["human_input_recorded"], recorded_json);
    assert_eq!(serde_json::from_value::<Task>(task_json)?, task);
    assert_eq!(serde_json::from_value::<Task>(quiet_json)?, quiet);
    assert_eq!(serde_json::from_value::<TaskSummary>(listed_json)?, listed);
    assert_eq!(older, whole_task());

    Ok(())
}

#[test]
fn a_forecast_carries_its_topic_only_when_it_has_one() -> TestResult {
    // Arrange
    let forecast = |topic| HumanInput {
        topic,
        kind: Some(Kind::Approval),
        level: Level::Required,
        set_at_ms: 2_000,
        what: Some("land it".to_owned()),
        when: Some(When::AtLanding),
    };
    let with = forecast(Some(Topic::PublicApiBreak));
    let without = forecast(None);

    // Act
    let with_json = serde_json::to_value(&with)?;
    let without_json = serde_json::to_value(&without)?;
    let older = serde_json::from_value::<HumanInput>(without_json.clone())?;
    let unknown = serde_json::from_value::<HumanInput>(json!({
        "level": "likely", "kind": "decision", "when": "mid_work", "what": "x",
        "set_at_ms": 1, "topic": "lunch",
    }));

    // Assert
    assert_eq!(with_json["topic"], "public_api_break");
    assert_eq!(without_json.get("topic"), None);
    assert_eq!(serde_json::from_value::<HumanInput>(with_json)?, with);
    assert_eq!(older, without);
    assert!(unknown.is_err());

    Ok(())
}

#[test]
fn the_events_of_standing_decisions_serialize_as_their_names() -> TestResult {
    // Arrange
    let kinds = [EventKind::DecisionSet, EventKind::DecisionRevoked];

    // Act
    let json = serde_json::to_value(kinds)?;

    // Assert
    assert_eq!(
        json,
        serde_json::json!(["decision_set", "decision_revoked"])
    );
    assert_eq!(
        kinds.map(EventKind::as_str),
        ["decision_set", "decision_revoked"]
    );

    Ok(())
}

#[test]
fn the_events_of_recorded_decisions_serialize_as_their_names() -> TestResult {
    // Arrange
    let kinds = [
        EventKind::DecisionRecorded,
        EventKind::AgentsDecideSet,
        EventKind::RuleSet,
        EventKind::RuleRevoked,
    ];
    let names = [
        "decision_recorded",
        "agents_decide_set",
        "rule_set",
        "rule_revoked",
    ];

    // Act
    let json = serde_json::to_value(kinds)?;

    // Assert
    assert_eq!(json, serde_json::json!(names));
    assert_eq!(kinds.map(EventKind::as_str), names);

    Ok(())
}

#[test]
fn a_project_from_a_sync_older_than_the_setting_reads_as_one_whose_agents_decide() -> TestResult {
    // Arrange
    let older = serde_json::json!({ "created_at_ms": 1, "key": "acme", "name": "Acme" });
    let off = Project {
        agents_decide: false,
        ..project()
    };

    // Act
    let read: Project = serde_json::from_value(older)?;
    let kept: Project = serde_json::from_value(serde_json::to_value(&off)?)?;

    // Assert
    assert!(read.agents_decide);
    assert_eq!(kept, off);

    Ok(())
}

#[test]
fn the_event_of_a_passed_time_box_serializes_as_its_name() -> TestResult {
    // Act
    let json = serde_json::to_value(EventKind::TimeBoxPassed)?;

    // Assert
    assert_eq!(json, json!("time_box_passed"));
    assert_eq!(EventKind::TimeBoxPassed.as_str(), "time_box_passed");

    Ok(())
}

#[test]
fn the_events_of_review_schedules_and_records_serialize_as_their_names() -> TestResult {
    // Arrange
    let kinds = [
        EventKind::ReviewScheduleSet,
        EventKind::ReviewScheduleRemoved,
        EventKind::ReviewRecorded,
    ];

    // Act
    let json = serde_json::to_value(kinds)?;

    // Assert
    let names = [
        "review_schedule_set",
        "review_schedule_removed",
        "review_recorded",
    ];
    assert_eq!(json, json!(names));
    assert_eq!(kinds.map(EventKind::as_str), names);

    Ok(())
}

#[test]
fn a_task_carries_its_review_only_when_it_has_one() -> TestResult {
    // Arrange
    let mut review = whole_task();
    review.kind = TaskKind::Review;
    review.review = Some(ReviewTask {
        lens: Lens::Security,
        since_seq: 120,
        since_ms: 5_000,
        time_box_hours: 4,
    });

    // Act
    let plain = serde_json::to_value(whole_task())?;
    let review_json = serde_json::to_value(&review)?;

    // Assert
    assert!(plain.get("review").is_none(), "{plain}");
    assert_eq!(
        review_json["review"],
        json!({ "lens": "security", "since_seq": 120, "since_ms": 5_000, "time_box_hours": 4 })
    );
    assert_eq!(review_json["kind"], json!("review"));
    assert_eq!(serde_json::from_value::<Task>(review_json)?, review);
    assert_eq!(serde_json::from_value::<Task>(plain)?, whole_task());

    Ok(())
}

#[test]
fn a_task_carries_its_research_and_outcome_only_when_it_has_them() -> TestResult {
    // Arrange
    let research = Research {
        hypothesis: "A fixed pool halves the build time".to_owned(),
        out_of_scope: Vec::new(),
        signal: "The cold build takes under ten minutes".to_owned(),
        time_box_hours: 8,
    };
    let mut filed = whole_task();
    filed.kind = TaskKind::Research;
    filed.research = Some(research);
    let mut finished = filed.clone();
    finished.research_outcome = Some(ResearchOutcome::Refuted);
    let mut scoped = filed.clone();
    if let Some(research) = scoped.research.as_mut() {
        research.out_of_scope = vec!["Windows".to_owned()];
    }
    let mut listed = summary(13, TaskState::InProgress);
    listed.kind = TaskKind::Research;
    listed.research_outcome = Some(ResearchOutcome::Inconclusive);
    listed.time_box_ends_at_ms = Some(9_000);

    // Act
    let plain = serde_json::to_value(whole_task())?;
    let filed_json = serde_json::to_value(&filed)?;
    let finished_json = serde_json::to_value(&finished)?;
    let scoped_json = serde_json::to_value(&scoped)?;
    let plain_summary = serde_json::to_value(summary(13, TaskState::Unclaimed))?;
    let listed_json = serde_json::to_value(&listed)?;

    // Assert
    for value in [&plain, &plain_summary] {
        assert!(value.get("research").is_none(), "{value}");
        assert!(value.get("research_outcome").is_none(), "{value}");
        assert!(value.get("time_box_ends_at_ms").is_none(), "{value}");
    }
    assert_eq!(
        filed_json["research"],
        json!({
            "hypothesis": "A fixed pool halves the build time",
            "signal": "The cold build takes under ten minutes",
            "time_box_hours": 8
        })
    );
    assert!(filed_json.get("research_outcome").is_none());
    assert_eq!(finished_json["research_outcome"], json!("refuted"));
    assert_eq!(scoped_json["research"]["out_of_scope"], json!(["Windows"]));
    assert_eq!(listed_json["research_outcome"], json!("inconclusive"));
    assert_eq!(listed_json["time_box_ends_at_ms"], json!(9_000));
    assert_eq!(listed_json["kind"], json!("research"));
    assert_eq!(serde_json::from_value::<Task>(filed_json)?, filed);
    assert_eq!(serde_json::from_value::<Task>(finished_json)?, finished);
    assert_eq!(serde_json::from_value::<Task>(scoped_json)?, scoped);
    assert_eq!(serde_json::from_value::<Task>(plain)?, whole_task());
    assert_eq!(serde_json::from_value::<TaskSummary>(listed_json)?, listed);
    assert_eq!(
        serde_json::from_value::<TaskSummary>(plain_summary)?,
        summary(13, TaskState::Unclaimed)
    );

    Ok(())
}

#[test]
fn a_recorded_input_names_the_topic_of_a_decision_only_when_one_gave_it() -> TestResult {
    // Arrange
    let answer = |topic| HumanInputRecorded {
        at_ms: 3_000,
        by: "octocat".to_owned(),
        text: "Merge it".to_owned(),
        topic,
    };
    let decided = answer(Some(Topic::Merge));
    let person = answer(None);

    // Act
    let decided_json = serde_json::to_value(&decided)?;
    let person_json = serde_json::to_value(&person)?;
    let older = serde_json::from_value::<HumanInputRecorded>(person_json.clone())?;

    // Assert
    assert_eq!(
        decided_json,
        json!({ "at_ms": 3_000, "by": "octocat", "text": "Merge it", "topic": "merge" })
    );
    assert_eq!(
        person_json,
        json!({ "at_ms": 3_000, "by": "octocat", "text": "Merge it" })
    );
    assert_eq!(
        serde_json::from_value::<HumanInputRecorded>(decided_json)?,
        decided
    );
    assert_eq!(
        older, person,
        "a Sync older than the field reads as a person's"
    );

    Ok(())
}

#[test]
fn an_actor_and_a_token_summary_have_stable_json() -> TestResult {
    // Arrange
    let token = TokenSummary {
        created_at_ms: 1_000,
        id: "tok_0123".to_owned(),
        last_used_at_ms: None,
        name: "laptop".to_owned(),
    };

    // Act
    let actor_json = serde_json::to_value(actor())?;
    let token_json = serde_json::to_value(&token)?;

    // Assert
    assert_eq!(
        actor_json,
        json!({ "github_id": 1, "github_login": "octocat" })
    );
    assert_eq!(
        token_json,
        json!({
            "created_at_ms": 1000, "id": "tok_0123", "last_used_at_ms": null, "name": "laptop"
        })
    );
    assert_eq!(serde_json::from_value::<Actor>(actor_json)?, actor());
    assert_eq!(serde_json::from_value::<TokenSummary>(token_json)?, token);

    Ok(())
}

#[test]
fn member_roles_serialize_as_their_names() -> TestResult {
    // Arrange
    let roles = [MemberRole::Owner, MemberRole::Member];

    // Act
    let values = serde_json::to_value(roles)?;

    // Assert
    assert_eq!(values, json!(["owner", "member"]));
    assert_eq!(roles.map(MemberRole::as_str), ["owner", "member"]);

    Ok(())
}

#[test]
fn a_standing_decision_has_stable_json() -> TestResult {
    // Arrange
    let decision = StandingDecision {
        set_at_ms: 3_000,
        set_by: "octocat".to_owned(),
        text: "Merge when the checks are green.".to_owned(),
        topic: Topic::Merge,
    };

    // Act
    let value = serde_json::to_value(&decision)?;

    // Assert
    assert_eq!(
        value,
        json!({
            "set_at_ms": 3000, "set_by": "octocat",
            "text": "Merge when the checks are green.", "topic": "merge"
        })
    );
    assert_eq!(serde_json::from_value::<StandingDecision>(value)?, decision);

    Ok(())
}

#[test]
fn complete_values_serialize_to_exact_bytes() -> Result<(), serde_json::Error> {
    // Arrange
    let input = HumanInput {
        kind: Some(Kind::Decision),
        level: Level::Required,
        set_at_ms: 1_500,
        what: Some("pick the model".to_owned()),
        topic: Some(Topic::Merge),
        when: Some(When::BeforeStart),
    };
    let recorded = HumanInputRecorded {
        at_ms: 2_500,
        by: "octocat".to_owned(),
        text: "Use the small one.".to_owned(),
        topic: Some(Topic::Merge),
    };
    let mut asking = whole_task();
    asking.human_input = Some(input.clone());

    // Act
    let bytes = [
        serde_json::to_string(&input)?,
        serde_json::to_string(&recorded)?,
        serde_json::to_string(&actor())?,
        serde_json::to_string(&holder())?,
        serde_json::to_string(&block())?,
        serde_json::to_string(&event())?,
        serde_json::to_string(&milestone())?,
        serde_json::to_string(&counts())?,
        serde_json::to_string(&project())?,
        serde_json::to_string(&summary(12, TaskState::InProgress))?,
        serde_json::to_string(&done_task())?,
        serde_json::to_string(&asking)?,
        serde_json::to_string(&spread())?,
        serde_json::to_string(&timing(2, true))?,
    ];

    // Assert
    let expected = [
        r#"{"kind":"decision","level":"required","set_at_ms":1500,"what":"pick the model","topic":"merge","when":"before_start"}"#,
        r#"{"at_ms":2500,"by":"octocat","text":"Use the small one.","topic":"merge"}"#,
        r#"{"github_id":1,"github_login":"octocat"}"#,
        r#"{"claimed_at_ms":2000,"github_login":"octocat","last_activity_at_ms":3000,"session":"api"}"#,
        r#"{"reason":"the owner's decision","since_ms":1500}"#,
        r#"{"actor":"octocat","at_ms":5000,"body":"Started","kind":"note_added","milestone":null,"seq":7,"session":null,"task":12}"#,
        r#"{"closed_at_ms":null,"created_at_ms":1000,"created_by":"octocat","depends_on":[1,2],"goal":"Customers sign in with a link.","number":3,"position":1,"status":"open","title":"Passwordless sign-in","updated_at_ms":2000}"#,
        r#"{"canceled":1,"closed":4,"done":3,"in_progress":2,"stale":1,"unclaimed":3}"#,
        r#"{"agents_decide":true,"created_at_ms":1000,"key":"acme","name":"Acme","repositories":["acme/docs"]}"#,
        r#"{"holder":null,"milestone":3,"number":12,"state":"in_progress","title":"Task 12","updated_at_ms":4000}"#,
        r#"{"brief":"Goal","closed_at_ms":6000,"created_at_ms":1000,"created_by":"octocat","depends_on":[3,5],"follows_up":9,"links":[{"label":"pull request","target":"https://github.com/acme/docs/pull/1"}],"milestone":3,"number":12,"result_url":"https://github.com/acme/docs/pull/1","state":"done","summary":"Added search","title":"Add search","updated_at_ms":6000}"#,
        r#"{"brief":"","closed_at_ms":null,"created_at_ms":1000,"created_by":"octocat","depends_on":null,"follows_up":null,"human_input":{"kind":"decision","level":"required","set_at_ms":1500,"what":"pick the model","topic":"merge","when":"before_start"},"links":null,"milestone":3,"number":13,"result_url":null,"state":"unclaimed","summary":null,"title":"Task 13","updated_at_ms":1000}"#,
        r#"{"median":5,"p90":9}"#,
        r#"{"blocked_ms":{"median":5,"p90":9},"blocked_tasks":1,"churn":{"median":5,"p90":9},"cycle_ms":{"median":5,"p90":9},"lead_ms":{"median":5,"p90":9},"tasks":2,"waiting_ms":{"median":5,"p90":9}}"#,
    ];
    assert_eq!(bytes, expected);

    Ok(())
}

#[test]
fn enums_serialize_to_exact_bytes() -> Result<(), serde_json::Error> {
    // Arrange
    let kinds = [
        TaskKind::Task,
        TaskKind::Bug,
        TaskKind::Checkpoint,
        TaskKind::Research,
        TaskKind::Review,
    ];
    let outcomes = ResearchOutcome::ALL;
    let states = [
        TaskState::Unclaimed,
        TaskState::InProgress,
        TaskState::Stale,
        TaskState::Done,
        TaskState::Canceled,
    ];
    let statuses = [
        MilestoneStatus::Open,
        MilestoneStatus::Done,
        MilestoneStatus::Canceled,
    ];
    let scopes = [RoadmapScope::All, RoadmapScope::Milestone(4)];

    // Act
    let bytes = [
        serde_json::to_string(&kinds)?,
        serde_json::to_string(&outcomes)?,
        serde_json::to_string(&states)?,
        serde_json::to_string(&statuses)?,
        serde_json::to_string(&ForecastLevel::ALL)?,
        serde_json::to_string(&[MemberRole::Owner, MemberRole::Member])?,
        serde_json::to_string(&scopes)?,
    ];

    // Assert
    assert_eq!(
        bytes,
        [
            r#"["task","bug","checkpoint","research","review"]"#,
            r#"["confirmed","refuted","inconclusive"]"#,
            r#"["unclaimed","in_progress","stale","done","canceled"]"#,
            r#"["open","done","canceled"]"#,
            r#"["none","likely","certain","required","unset"]"#,
            r#"["owner","member"]"#,
            r#"["all",{"milestone":4}]"#,
        ]
    );

    Ok(())
}

#[test]
fn a_holder_marked_held_names_the_time_and_one_without_a_mark_reads_as_before() -> TestResult {
    // Arrange
    let held = Holder {
        held_until_ms: Some(9_000),
        ..holder()
    };

    // Act
    let held_json = serde_json::to_value(&held)?;
    let plain_json = serde_json::to_value(holder())?;

    // Assert
    assert_eq!(held_json["held_until_ms"], json!(9_000));
    assert_eq!(plain_json.get("held_until_ms"), None);
    assert_eq!(serde_json::from_value::<Holder>(held_json)?, held);
    assert_eq!(serde_json::from_value::<Holder>(plain_json)?, holder());

    Ok(())
}

#[test]
fn a_block_without_a_wait_or_date_reads_as_an_outside_wait_and_serializes_as_before() -> TestResult
{
    // Arrange
    let old = r#"{"reason":"the owner's decision","since_ms":1500}"#;

    // Act
    let read: Blocked = serde_json::from_str(old)?;
    let written = serde_json::to_string(&read)?;

    // Assert
    assert_eq!(read, block());
    assert_eq!(read.waits_on, Wait::Outside);
    assert_eq!(read.check_at_ms, None);
    assert_eq!(written, old);

    Ok(())
}

#[test]
fn a_block_names_its_wait_and_recheck_date_and_each_kind_round_trips() -> TestResult {
    // Arrange
    let person = Wait::Person {
        github_id: 7,
        github_login: "hubot".to_owned(),
    };
    let cases = [
        (
            person,
            json!({ "kind": "person", "github_id": 7, "github_login": "hubot" }),
            "person",
        ),
        (Wait::Date, json!({ "kind": "date" }), "date"),
        (Wait::Outside, json!({ "kind": "outside" }), "outside"),
    ];

    for (wait, expected, name) in cases {
        let blocked = Blocked {
            waits_on: wait.clone(),
            check_at_ms: Some(9_000),
            ..block()
        };

        // Act
        let json = serde_json::to_value(&blocked)?;

        // Assert
        assert_eq!(json["check_at_ms"], json!(9_000), "{name}");
        assert_eq!(json.get("waits_on").is_some(), !wait.is_outside(), "{name}");
        if !wait.is_outside() {
            assert_eq!(json["waits_on"], expected, "{name}");
        }
        assert_eq!(serde_json::from_value::<Blocked>(json)?, blocked, "{name}");
        assert_eq!(wait.as_str(), name);
        assert_eq!(serde_json::from_value::<Wait>(expected)?, wait, "{name}");
    }

    Ok(())
}

#[test]
fn research_answered_by_a_sync_from_before_its_name_reads_as_research() -> TestResult {
    // Arrange: a finished task and a list row as such a Sync answers them.
    let rename = |mut value: serde_json::Value| {
        value["kind"] = json!("spike");
        if let Some(fields) = value.as_object_mut() {
            for (old, new) in [("spike", "research"), ("spike_outcome", "research_outcome")] {
                if let Some(field) = fields.remove(new) {
                    fields.insert(old.to_owned(), field);
                }
            }
        }

        value
    };
    let mut task = whole_task();
    task.kind = TaskKind::Research;
    task.research = Some(Research {
        hypothesis: "A fixed pool halves the build time".to_owned(),
        out_of_scope: Vec::new(),
        signal: "The cold build takes under ten minutes".to_owned(),
        time_box_hours: 8,
    });
    task.research_outcome = Some(ResearchOutcome::Refuted);
    let mut listed = summary(13, TaskState::Done);
    listed.kind = TaskKind::Research;
    listed.research_outcome = Some(ResearchOutcome::Refuted);
    let old_task = rename(serde_json::to_value(&task)?);
    let old_listed = rename(serde_json::to_value(&listed)?);

    // Act
    let read: Task = serde_json::from_value(old_task.clone())?;
    let row: TaskSummary = serde_json::from_value(old_listed)?;

    // Assert
    assert_eq!(old_task["spike_outcome"], json!("refuted"));
    assert!(old_task.get("research").is_none());
    assert_eq!(read, task);
    assert_eq!(row, listed);

    Ok(())
}

#[test]
fn a_sentence_counts_research_as_a_research_task_and_every_other_kind_by_its_name() {
    // Arrange
    let nouns = [
        (TaskKind::Task, "task"),
        (TaskKind::Bug, "bug"),
        (TaskKind::Checkpoint, "checkpoint"),
        (TaskKind::Research, "research task"),
        (TaskKind::Review, "review"),
    ];

    for (kind, noun) in nouns {
        // Act and assert
        assert_eq!(kind.noun(), noun);
    }
}
