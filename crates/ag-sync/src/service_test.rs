//! Use cases over the in-memory store, a manual clock, and counting
//! randomness.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use ag_sync_types::checkpoint::OpenGraph;
use ag_sync_types::dependency::Edge;
use ag_sync_types::human_input::{Forecast, Kind, Level, When};
use ag_sync_types::idea::IdeaState;
use ag_sync_types::limit::{OWNER_QUEUE_TASKS, STATUS_STALE_TASKS};
use ag_sync_types::milestone::MilestoneRank;
use ag_sync_types::model::{
    Actor, ChainDependency, DoneWork, EventKind, FinishedTask, MilestoneStatus, Parallel,
    RoadmapScope, SpikeOutcome, StatusMilestone, TaskCounts, TaskDetail, TaskKind, TaskState,
    TaskSummary, WaitedOn, WaveWidth,
};
use ag_sync_types::proposal::{
    NewMilestone as ProposedNewMilestone, Proposal, ProposedMilestone, ProposedTask,
};
use ag_sync_types::roadmap::{OpenRead, RoadmapLimits, RoadmapRead};
use async_trait::async_trait;
use futures_util::FutureExt;

use super::test_support::{
    Harness, MILESTONE_GOAL, MILESTONE_TITLE, OWNER, PROJECT_KEY, STALE_AFTER_MS, STRANGER, access,
    actor, failing_service, hubot, octocat, own,
};
use super::{
    CONTEXT_CLOSED_TASKS, CONTEXT_GROUP_ROWS, CONTEXT_MILESTONES, MILESTONE_GROUP_ROWS,
    ParallelWork, PlannedRequest, ReadyOrder, ReadyTasks, SyncService, TASK_EVENTS, TaskRequest,
    sort_ready,
};
use crate::access::test_support::FakeAccessTokens;
use crate::body::{
    AcceptIdea, CancelTask, CreateProject, CreateTask, CreateToken, FinishTask, IdeaAccepted,
    PossiblyRelated, RecordHumanInput, RejectIdea, RelatedReason, RelatedTask, ReleaseClaim,
    ReportActivity, StartWork, SubmitIdea, TaskAction,
};
use crate::clock::test_support::{ManualClock, TEST_NOW_MS};
use crate::domain::block_wait::Named;
use crate::domain::dependency::{Cost, DependencyChange};
use crate::domain::idea::IdeaId;
use crate::domain::project::ProjectId;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::related::{self, Reason, Related};
use crate::domain::search::Scope;
use crate::embedding::engine::Engine;
use crate::embedding::query::{Queries, Unavailable};
use crate::embedding::{EmbedError, Embedder};
use crate::entropy::test_support::CountingEntropy;
use crate::planner::EveryProject;
use crate::store::test_support::FailingStore;
use crate::store::{ReviewFound, Store};

/// Result type of the suite.
type TestResult = Result<(), SyncError>;

fn request(title: &str, claim: bool) -> TaskRequest {
    TaskRequest {
        spike: ag_sync_types::spike::Draft::default(),
        acceptance_criteria: vec!["It works".to_owned()],
        found_in: None,
        human_input: Some(Forecast::none()),
        kind: TaskKind::Task,
        links: Vec::new(),
        brief: format!("Goal of {title}\nDone when it works"),
        claim,
        depends_on: Vec::new(),
        follows_up: None,
        milestone: 1,
        not_duplicates: Vec::new(),
        repository: None,
        session: Some("api".to_owned()),
        title: title.to_owned(),
        worker: None,
    }
}

fn admin_task(title: &str) -> CreateTask {
    CreateTask {
        spike: None,
        human_input: None,
        acceptance_criteria: Vec::new(),
        found_in: None,
        kind: TaskKind::Task,
        links: Vec::new(),
        actor: actor(),
        brief: String::new(),
        depends_on: Vec::new(),
        follows_up: None,
        milestone: 1,
        repository: None,
        session: None,
        title: title.to_owned(),
    }
}

fn action() -> TaskAction {
    TaskAction { actor: actor() }
}

fn cancel() -> CancelTask {
    CancelTask {
        actor: actor(),
        reason: "Superseded by #12".to_owned(),
    }
}

fn work(title: &str) -> StartWork {
    StartWork {
        actor: Actor {
            github_id: OWNER,
            github_login: "octocat".to_owned(),
        },
        brief: format!("{title}\n\nThe whole message."),
        not_duplicates: Vec::new(),
        repository: "github.com/acme/app".to_owned(),
        session: Some("studio 3f9c2a".to_owned()),
        takeover: None,
        task_number: None,
        title: title.to_owned(),
    }
}

fn invalid(error: Result<impl std::fmt::Debug, SyncError>, expected: &str) -> bool {
    matches!(error, Err(SyncError::Refused(Refusal::Invalid(message))) if message == expected)
}

#[tokio::test]
async fn the_project_list_names_at_most_ten_open_milestones_in_position_order() -> TestResult {
    // Arrange: milestones 2 to 12 join milestone 1; 5 is placed before 1
    // and 7 closes, which leaves eleven open.
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    for number in 2..=12_u64 {
        let placement = if number == 5 {
            (Some(1), None)
        } else {
            (None, None)
        };
        let title = format!("Milestone {number}");
        service
            .create_milestone(
                project,
                &octocat(),
                (&title, "A goal.", &[]),
                &[],
                placement,
            )
            .await?;
    }
    service
        .close_milestone(project, &octocat(), 7, MilestoneStatus::Done, None)
        .await?;

    // Act
    let listed = service.list_projects(OWNER).await?;

    // Assert
    let open: Vec<u64> = listed.projects[0]
        .open_milestones
        .iter()
        .flatten()
        .map(|milestone| milestone.number)
        .collect();
    assert_eq!(open, [5, 1, 2, 3, 4, 6, 8, 9, 10, 11]);
    assert_eq!(
        listed.projects[0]
            .open_milestones
            .as_ref()
            .and_then(|open| open.get(1))
            .map(|milestone| milestone.title.as_str()),
        Some(MILESTONE_TITLE)
    );

    Ok(())
}

#[tokio::test]
async fn projects_are_created_validated_and_listed_with_counts() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_task(project, &octocat(), &request("Held", true))
        .await?;
    service
        .create_task(project, &octocat(), &request("Free", false))
        .await?;
    let nameless = CreateProject {
        actor: Actor {
            github_id: 1,
            github_login: String::new(),
        },
        key: "web".to_owned(),
        name: "Web".to_owned(),
        repositories: Vec::new(),
    };
    let duplicate = CreateProject {
        actor: actor(),
        key: PROJECT_KEY.to_owned(),
        name: "Again".to_owned(),
        repositories: Vec::new(),
    };

    // Act
    let listed = service.list_projects(OWNER).await?;
    let refused_actor = service.create_project(OWNER, &nameless).await;
    let refused_key = service
        .create_project(
            OWNER,
            &CreateProject {
                key: "Web".to_owned(),
                ..duplicate.clone()
            },
        )
        .await;
    let exists = service.create_project(OWNER, &duplicate).await;

    // Assert
    assert_eq!(listed.projects.len(), 1);
    assert_eq!(listed.projects[0].project.key, PROJECT_KEY);
    assert_eq!(
        listed.projects[0].project.repositories,
        Vec::<String>::new()
    );
    assert_eq!(
        listed.projects[0].counts,
        TaskCounts {
            canceled: 0,
            closed: 0,
            done: 0,
            in_progress: 1,
            stale: 0,
            unclaimed: 1,
        }
    );
    assert!(invalid(
        refused_actor,
        "actor.github_login must be 1 to 100 characters"
    ));
    assert!(matches!(
        refused_key,
        Err(SyncError::Refused(Refusal::Invalid(message))) if message.starts_with("key must be")
    ));
    assert!(matches!(
        exists,
        Err(SyncError::Refused(Refusal::ProjectExists))
    ));

    Ok(())
}

#[tokio::test]
async fn create_project_seeds_onboarding_milestone_and_tasks() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let request = CreateProject {
        actor: actor(),
        key: "docs".to_owned(),
        name: "Docs".to_owned(),
        repositories: vec!["acme/app".to_owned(), "acme/web".to_owned()],
    };

    // Act
    service.create_project(OWNER, &request).await?;
    let docs = own("docs")?;
    let board = service.board(&docs).await?;
    let pending = harness
        .store
        .pending_embeddings("fake-words@1", None, 10)
        .await?;

    // Assert
    assert_eq!(board.milestones.len(), 1);
    assert_eq!(board.milestones[0].milestone.number, 1);
    assert_eq!(board.milestones[0].milestone.title, "Sync onboarding");
    assert_eq!(board.unclaimed.len(), 2);
    assert_eq!(board.unclaimed[0].repository.as_deref(), Some("acme/app"));
    assert_eq!(board.unclaimed[1].repository.as_deref(), Some("acme/web"));
    assert_eq!(pending.len(), 2);

    Ok(())
}

#[tokio::test]
async fn an_agent_creates_onboarded_projects_for_its_account_up_to_the_days_limit() -> TestResult {
    // Arrange: the account owns the harness's own project, which the
    // administrator created.
    let harness = Harness::new().await?;
    let service = &harness.service;
    let request = |key: &str| CreateProject {
        actor: Actor {
            github_id: OWNER,
            github_login: "octocat".to_owned(),
        },
        key: key.to_owned(),
        name: "Docs".to_owned(),
        repositories: vec!["acme/docs".to_owned()],
    };

    // Act
    let created = service.create_project_for_agent(&request("docs")).await?;
    let taken = service.create_project_for_agent(&request("docs")).await;
    let invalid_key = service.create_project_for_agent(&request("Docs")).await;
    service.create_project_for_agent(&request("site")).await?;
    service.create_project_for_agent(&request("blog")).await?;
    let limited = service.create_project_for_agent(&request("more")).await;
    let plain = service.create_project(OWNER, &request("more")).await;
    let board = service.board(&own("docs")?).await?;

    // Assert
    assert_eq!(created.key, "docs");
    assert_eq!(created.repositories, ["acme/docs"]);
    assert_eq!(board.milestones[0].milestone.title, "Sync onboarding");
    assert_eq!(board.unclaimed.len(), 1);
    assert!(matches!(
        taken,
        Err(SyncError::Refused(Refusal::ProjectExists))
    ));
    assert!(matches!(
        invalid_key,
        Err(SyncError::Refused(Refusal::Invalid(message))) if message.starts_with("key must be")
    ));
    assert!(matches!(
        limited,
        Err(SyncError::Refused(Refusal::LimitReached(message)))
            if message.starts_with("This account created 3 projects today")
    ));
    assert!(plain.is_ok(), "{plain:?}");

    Ok(())
}

#[tokio::test]
async fn the_board_groups_tasks_by_state_and_shows_the_latest_events() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_task(project, &octocat(), &request("Quiet", true))
        .await?;
    harness.clock.advance(STALE_AFTER_MS + 1);
    service
        .create_task(project, &hubot(), &request("Active", true))
        .await?;
    service
        .create_task_as_administrator(&own(PROJECT_KEY)?, &admin_task("Free"))
        .await?;
    service
        .create_task_as_administrator(&own(PROJECT_KEY)?, &admin_task("Dropped"))
        .await?;
    service
        .cancel_task(&own(PROJECT_KEY)?, 4, &cancel())
        .await?;

    // Act
    let board = service.board(&own(PROJECT_KEY)?).await?;
    let unknown = service.board(&own("missing")?).await;

    // Assert
    let in_progress: Vec<(u64, TaskState)> = board
        .in_progress
        .iter()
        .map(|task| (task.number, task.state))
        .collect();
    assert_eq!(
        in_progress,
        [(1, TaskState::Stale), (2, TaskState::InProgress)]
    );
    let unclaimed: Vec<u64> = board.unclaimed.iter().map(|task| task.number).collect();
    assert_eq!(unclaimed, [3]);
    let closed: Vec<(u64, TaskState)> = board
        .closed
        .iter()
        .map(|task| (task.number, task.state))
        .collect();
    assert_eq!(closed, [(4, TaskState::Canceled)]);
    assert_eq!(board.latest_seq, 8);
    assert_eq!(board.events.len(), 8);
    assert_eq!(board.events[7].kind, EventKind::TaskCanceled);
    assert_eq!(board.project.key, PROJECT_KEY);
    assert!(matches!(
        unknown,
        Err(SyncError::Refused(Refusal::ProjectNotFound))
    ));

    Ok(())
}

#[tokio::test]
async fn the_status_bounds_stale_and_active_tasks_apart() -> TestResult {
    // Arrange: more stale tasks than the status answers cannot crowd out
    // the one in progress, nor the one done.
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let stale = u64::try_from(STATUS_STALE_TASKS).unwrap_or(u64::MAX) + 2;
    for number in 1..=stale + 2 {
        service
            .create_task_as_administrator(
                &own(PROJECT_KEY)?,
                &admin_task(&format!("Task {number}")),
            )
            .await?;
    }
    for number in 1..=stale {
        service
            .claim_task(project, &octocat(), number, Some("studio"), false, None)
            .await?;
    }
    harness.clock.advance(STALE_AFTER_MS + 1);
    service
        .claim_task(project, &octocat(), stale + 1, None, false, None)
        .await?;
    let finished = service
        .claim_task(project, &octocat(), stale + 2, None, false, None)
        .await?;
    service
        .finish_task(
            project,
            &octocat(),
            stale + 2,
            &finished.claim_id,
            (
                "Shipped",
                Some("https://github.com/acme/app/pull/9"),
                false,
                None,
            ),
            None,
        )
        .await?;
    harness.clock.advance(STALE_AFTER_MS);

    // Act
    let status = service.status(&own(PROJECT_KEY)?).await?;

    // Assert
    assert_eq!(
        (
            status.counts.stale,
            status.counts.in_progress,
            status.counts.done
        ),
        (stale, 1, 1)
    );
    assert_eq!(status.stale.len(), STATUS_STALE_TASKS);
    assert_eq!(
        (status.stale[0].number, status.stale[0].state),
        (1, TaskState::Stale)
    );
    let holder = status.stale[0].holder.clone();
    assert_eq!(
        holder.map(|holder| (holder.github_login, holder.session)),
        Some(("octocat".to_owned(), Some("studio".to_owned())))
    );
    let active: Vec<(u64, TaskState)> = status
        .active
        .iter()
        .map(|task| (task.number, task.state))
        .collect();
    assert_eq!(
        active,
        [(stale + 1, TaskState::InProgress)],
        "at the threshold"
    );
    assert_eq!(
        status.finished,
        [FinishedTask {
            first_claimed_at_ms: Some(TEST_NOW_MS + STALE_AFTER_MS + 1),
            closed_at_ms: TEST_NOW_MS + STALE_AFTER_MS + 1,
            milestone: 1,
            number: stale + 2,
            repository: None,
            result_url: Some("https://github.com/acme/app/pull/9".to_owned()),
            title: format!("Task {}", stale + 2),
        }]
    );

    Ok(())
}

#[tokio::test]
async fn the_status_names_its_clock_its_threshold_and_each_goals_first_line() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    service
        .create_milestone(
            &harness.project,
            &octocat(),
            ("Ship", "First line\nSecond line", &[]),
            &[],
            (None, None),
        )
        .await?;
    harness.clock.advance(5);

    // Act
    let status = service.status(&own(PROJECT_KEY)?).await?;
    let unknown = service.status(&own("missing")?).await;
    let not_theirs = service.status(&access(STRANGER, OWNER, PROJECT_KEY)?).await;

    // Assert
    assert_eq!(
        status.milestones,
        [
            StatusMilestone {
                closed_at_ms: None,
                counts: TaskCounts::default(),
                goal_line: MILESTONE_GOAL.to_owned(),
                number: 1,
                status: MilestoneStatus::Open,
                title: MILESTONE_TITLE.to_owned(),
            },
            StatusMilestone {
                closed_at_ms: None,
                counts: TaskCounts::default(),
                goal_line: "First line".to_owned(),
                number: 2,
                status: MilestoneStatus::Open,
                title: "Ship".to_owned(),
            }
        ]
    );
    assert_eq!(status.more_milestones, 0);
    assert_eq!(status.read_at_ms, TEST_NOW_MS + 5);
    assert_eq!(status.stale_after_ms, STALE_AFTER_MS);
    assert_eq!(status.project.key, PROJECT_KEY);
    for refused in [unknown, not_theirs] {
        assert!(matches!(
            refused,
            Err(SyncError::Refused(Refusal::ProjectNotFound))
        ));
    }

    Ok(())
}

#[tokio::test]
async fn a_cancellation_needs_a_reason_and_leaves_the_task_open_without_one() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    service
        .create_task_as_administrator(&own(PROJECT_KEY)?, &admin_task("Parent"))
        .await?;

    // Act
    let reasonless = service
        .cancel_task(
            &own(PROJECT_KEY)?,
            1,
            &CancelTask {
                reason: " ".to_owned(),
                ..cancel()
            },
        )
        .await;
    let detail = service.task_detail(&own(PROJECT_KEY)?, 1).await?;

    // Assert
    assert!(invalid(reasonless, "reason must be 1 to 2000 characters"));
    assert_eq!(detail.task.state, TaskState::Unclaimed);

    Ok(())
}

async fn anonymous_actor_refusals(
    service: &super::SyncService,
    project: &crate::domain::project::ProjectAccess,
) -> [Result<TaskDetail, SyncError>; 3] {
    let anonymous = TaskAction {
        actor: Actor {
            github_id: 1,
            github_login: " ".to_owned(),
        },
    };
    let refused_cancel = service
        .cancel_task(
            project,
            2,
            &CancelTask {
                actor: anonymous.actor.clone(),
                ..cancel()
            },
        )
        .await;
    let refused_release = service
        .release_task_as_administrator(project, 2, &anonymous)
        .await;
    let refused_creator = service
        .create_task_as_administrator(
            project,
            &CreateTask {
                actor: anonymous.actor,
                ..admin_task("Title")
            },
        )
        .await;

    [refused_cancel, refused_release, refused_creator]
}

#[tokio::test]
async fn administrators_create_cancel_and_release_tasks() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = own(PROJECT_KEY)?;
    service
        .create_task_as_administrator(&project, &admin_task("Parent"))
        .await?;
    service
        .claim_task(&harness.project, &octocat(), 1, None, false, None)
        .await?;
    service
        .create_milestone(
            &harness.project,
            &octocat(),
            ("Oven", "", &[]),
            &[],
            (None, None),
        )
        .await?;

    // Act
    let created = service
        .create_task_as_administrator(
            &project,
            &CreateTask {
                milestone: 2,
                ..admin_task(" Child\n")
            },
        )
        .await?;
    let released = service
        .release_task_as_administrator(&project, 1, &action())
        .await?;
    let canceled = service.cancel_task(&project, 1, &cancel()).await?;
    let detail = service.task_detail(&project, 2).await?;
    let untitled = service
        .create_task_as_administrator(&project, &admin_task(""))
        .await;
    let unknown_project = service
        .create_task_as_administrator(&own("missing")?, &admin_task("Lost"))
        .await;
    let unknown_task = service.task_detail(&project, 9).await;
    let refused_anonymous = anonymous_actor_refusals(service, &project).await;

    // Assert
    assert_eq!(created.task.title, "Child");
    assert_eq!(created.task.created_by, "admin");
    assert_eq!(created.task.state, TaskState::Unclaimed);
    assert_eq!(created.task.milestone, 2);
    assert_eq!(created.milestone.title, "Oven");
    assert_eq!(created.events.len(), 1);
    assert_eq!(released.holder, None);
    assert_eq!(released.task.state, TaskState::Unclaimed);
    assert_eq!(canceled.task.state, TaskState::Canceled);
    assert_eq!(canceled.task.summary.as_deref(), Some("Superseded by #12"));
    assert_eq!(
        canceled
            .events
            .last()
            .and_then(|event| event.body.as_deref()),
        Some("Superseded by #12")
    );
    assert_eq!(canceled.milestone.number, 1);
    assert_eq!(canceled.events.len(), 4);
    assert_eq!(detail.task.number, 2);
    assert_eq!(detail.task.state, TaskState::Unclaimed);
    assert!(invalid(untitled, "title must be 1 to 200 characters"));
    assert!(matches!(
        unknown_project,
        Err(SyncError::Refused(Refusal::ProjectNotFound))
    ));
    assert!(matches!(
        unknown_task,
        Err(SyncError::Refused(Refusal::TaskNotFound(9)))
    ));
    for refused in refused_anonymous {
        assert!(invalid(
            refused,
            "actor.github_login must be 1 to 100 characters"
        ));
    }

    Ok(())
}

#[tokio::test]
async fn agents_create_with_dependencies_and_change_them_later() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_task(project, &octocat(), &request("Write the rules", false))
        .await?;
    let planned = TaskRequest {
        acceptance_criteria: vec!["It works".to_owned()],
        depends_on: vec![1],
        ..request("Store the changes", false)
    };
    let administrators = CreateTask {
        depends_on: vec![1, 2],
        ..admin_task("Show the plan")
    };

    // Act
    let created = service.create_task(project, &octocat(), &planned).await?;
    let plain = service
        .create_task(project, &octocat(), &request("Release notes", false))
        .await?;
    let as_administrator = service
        .create_task_as_administrator(&own(PROJECT_KEY)?, &administrators)
        .await?;
    let refused = service
        .create_task(
            project,
            &octocat(),
            &TaskRequest {
                acceptance_criteria: vec!["It works".to_owned()],
                depends_on: vec![99],
                ..request("Lost step", false)
            },
        )
        .await;
    let changed = service
        .edit_task_dependencies(
            project,
            &octocat(),
            4,
            (
                DependencyChange {
                    add: vec![3],
                    remove: vec![1],
                },
                Some(" planner "),
            ),
        )
        .await?
        .detail;
    let history = service.task_detail(&own(PROJECT_KEY)?, 4).await?;
    let target = service.task_detail(&own(PROJECT_KEY)?, 1).await?;

    // Assert
    let summarized = |tasks: &[ag_sync_types::model::TaskSummary]| -> Vec<u64> {
        tasks.iter().map(|task| task.number).collect()
    };
    assert_eq!(summarized(&created.dependencies), [1]);
    assert_eq!(plain.dependencies, Vec::new());
    assert_eq!(
        as_administrator.dependencies.as_deref().map(summarized),
        Some(vec![1, 2])
    );
    assert!(invalid(
        refused,
        "depends_on names #99, which is no task of the project"
    ));
    assert_eq!(
        changed.dependencies.as_deref().map(summarized),
        Some(vec![2, 3])
    );
    assert_eq!(changed.task.depends_on, Some(vec![2, 3]));
    assert_eq!(
        history
            .events
            .iter()
            .map(|event| (event.kind, event.session.as_deref()))
            .collect::<Vec<_>>(),
        [
            (EventKind::TaskCreated, None),
            (EventKind::TaskDependencyRemoved, Some("planner")),
            (EventKind::TaskDependencyAdded, Some("planner")),
        ]
    );
    assert_eq!(target.dependents.as_deref().map(summarized), Some(vec![2]));

    Ok(())
}

#[tokio::test]
async fn editing_dependencies_refuses_an_empty_change_a_long_label_and_an_unknown_task()
-> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_task(project, &octocat(), &request("Write the rules", false))
        .await?;
    let touching = DependencyChange {
        add: vec![1],
        remove: Vec::new(),
    };

    // Act
    let too_long = service
        .edit_task_dependencies(
            project,
            &octocat(),
            1,
            (touching.clone(), Some(&"s".repeat(101))),
        )
        .await;
    let unknown_task = service
        .edit_task_dependencies(project, &octocat(), 9, (touching, None))
        .await;
    let nothing_named = service
        .edit_task_dependencies(project, &octocat(), 1, (DependencyChange::default(), None))
        .await;

    // Assert
    assert!(invalid(too_long, "session must be at most 100 characters"));
    assert!(invalid(
        nothing_named,
        "add or remove must name at least one task"
    ));
    assert!(matches!(
        unknown_task,
        Err(SyncError::Refused(Refusal::TaskNotFound(9)))
    ));

    Ok(())
}

#[tokio::test]
async fn a_task_created_without_a_claim_records_the_label_it_was_given() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let labeled = CreateTask {
        session: Some(" sync\tsonnet\n".to_owned()),
        ..admin_task("Labeled by an administrator")
    };
    let too_long = "s".repeat(101);

    // Act
    let agent = service
        .create_task(project, &octocat(), &request("Labeled by an agent", false))
        .await?;
    let administrator = service
        .create_task_as_administrator(&own(PROJECT_KEY)?, &labeled)
        .await?;
    let unlabeled = service
        .create_task_as_administrator(&own(PROJECT_KEY)?, &admin_task("Unlabeled"))
        .await?;
    let agent_too_long = service
        .create_task(
            project,
            &octocat(),
            &TaskRequest {
                acceptance_criteria: vec!["It works".to_owned()],
                session: Some(too_long.clone()),
                ..request("Too long for an agent", false)
            },
        )
        .await;
    let administrator_too_long = service
        .create_task_as_administrator(
            &own(PROJECT_KEY)?,
            &CreateTask {
                session: Some(too_long),
                ..admin_task("Too long for an administrator")
            },
        )
        .await;
    let detail = service
        .task_detail(&own(PROJECT_KEY)?, agent.task.number)
        .await?;

    // Assert
    assert_eq!(
        detail
            .events
            .first()
            .and_then(|event| event.session.as_deref()),
        Some("api")
    );
    assert_eq!(
        administrator
            .events
            .first()
            .and_then(|event| event.session.as_deref()),
        Some("sync sonnet")
    );
    assert_eq!(
        unlabeled.events.first().map(|event| event.session.clone()),
        Some(None)
    );
    for refused in [
        agent_too_long.map(|_| ()),
        administrator_too_long.map(|_| ()),
    ] {
        assert!(invalid(refused, "session must be at most 100 characters"));
    }

    Ok(())
}

#[tokio::test]
async fn tokens_are_answered_once_listed_without_the_secret_and_revoked() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let request = CreateToken {
        github_login: "octocat".to_owned(),
        name: "laptop".to_owned(),
    };

    // Act
    let created = service.create_token(583_231, &request).await?;
    let account = service.authenticate(&created.token).await?;
    let listed = service.list_tokens(583_231).await?;
    service.revoke_token(583_231, &created.summary.id).await?;
    let revoked = service.authenticate(&created.token).await?;
    let malformed = service.authenticate("agp_not-a-sync-token").await?;
    let unnamed = service
        .create_token(
            583_231,
            &CreateToken {
                name: String::new(),
                ..request.clone()
            },
        )
        .await;
    let loginless = service
        .create_token(
            583_231,
            &CreateToken {
                github_login: String::new(),
                ..request
            },
        )
        .await;

    // Assert
    assert_eq!(created.summary.id, format!("tok_{}", "01".repeat(12)));
    assert_eq!(created.token, format!("ags_{}", "02".repeat(32)));
    assert_eq!(
        account,
        Some(crate::domain::token::AuthenticatedToken {
            account: octocat(),
            project_key: None,
        })
    );
    assert_eq!(listed.tokens.len(), 1);
    assert_eq!(listed.tokens[0].name, "laptop");
    assert!(listed.tokens[0].last_used_at_ms.is_some());
    assert_eq!(revoked, None);
    assert_eq!(malformed, None);
    assert!(invalid(unnamed, "name must be 1 to 100 characters"));
    assert!(invalid(
        loginless,
        "github_login must be 1 to 100 characters"
    ));

    let mcp_created = service
        .create_mcp_token(
            &harness.project,
            &crate::body::CreateMcpToken {
                github_login: "octocat".to_owned(),
            },
        )
        .await?;
    let mcp_auth = service.authenticate(&mcp_created.token).await?;
    assert_eq!(
        mcp_auth,
        Some(crate::domain::token::AuthenticatedToken {
            account: octocat(),
            project_key: Some(harness.project.project.key.clone()),
        })
    );
    assert!(mcp_created.expires_at_ms > 0);
    assert_eq!(service.list_tokens(583_231).await?.tokens, Vec::new());

    Ok(())
}

#[tokio::test]
async fn issuing_a_secret_fails_when_randomness_does() -> TestResult {
    // Arrange
    let harness = Harness::without_entropy().await?;
    let service = &harness.service;
    service
        .create_task_as_administrator(&own(PROJECT_KEY)?, &admin_task("Task"))
        .await?;
    let token = CreateToken {
        github_login: "octocat".to_owned(),
        name: "laptop".to_owned(),
    };

    // Act
    let started = service.start_work(&harness.project, &work("Fix it")).await;
    let created_token = service.create_token(1, &token).await;
    let created_task = service
        .create_task(&harness.project, &octocat(), &request("Claimed", true))
        .await;
    let claimed = service
        .claim_task(&harness.project, &octocat(), 1, None, false, None)
        .await;

    // Assert
    assert!(matches!(started, Err(SyncError::Internal(_))));
    assert!(matches!(created_token, Err(SyncError::Internal(_))));
    assert!(matches!(created_task, Err(SyncError::Internal(_))));
    assert!(matches!(claimed, Err(SyncError::Internal(_))));

    Ok(())
}

#[tokio::test]
async fn a_key_names_a_project_only_when_it_is_valid_and_the_account_is_a_member() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;

    // Act
    let found = service.project_access(OWNER, PROJECT_KEY).await?;
    let outcomes = [
        service.project_access(OWNER, "other").await,
        service.project_access(OWNER, "Not A Key").await,
        service.project_access(STRANGER, PROJECT_KEY).await,
    ];

    // Assert
    assert_eq!(found, harness.project);
    for outcome in outcomes {
        assert!(
            matches!(outcome, Err(SyncError::Refused(Refusal::ProjectNotFound))),
            "an unknown key, an invalid key, and a stranger: {outcome:?}"
        );
    }

    Ok(())
}

#[tokio::test]
async fn the_context_cuts_each_group_and_counts_what_it_left_out() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let held = CONTEXT_GROUP_ROWS + 2;
    let unclaimed = CONTEXT_GROUP_ROWS + 1;
    let closed = CONTEXT_CLOSED_TASKS + 1;
    for index in 0..held {
        service
            .create_task(
                project,
                &octocat(),
                &request(&format!("Held w{index:04}"), true),
            )
            .await?;
    }
    for index in 0..unclaimed + closed {
        service
            .create_task_as_administrator(&own(PROJECT_KEY)?, &admin_task(&format!("Free {index}")))
            .await?;
    }
    for number in 1..=closed {
        let number = u64::try_from(held + unclaimed + number).unwrap_or_default();
        service
            .cancel_task(&own(PROJECT_KEY)?, number, &cancel())
            .await?;
    }

    // Act
    harness.clock.advance(7);
    let context = service.context(project, "octocat").await?;

    // Assert
    assert_eq!(context.read_at_ms, TEST_NOW_MS + 7);
    assert_eq!(context.board.in_progress.len(), CONTEXT_GROUP_ROWS);
    assert_eq!(context.more_in_progress, 2);
    assert_eq!(context.board.unclaimed.len(), CONTEXT_GROUP_ROWS);
    assert_eq!(context.more_unclaimed, 1);
    assert_eq!(context.board.closed.len(), CONTEXT_CLOSED_TASKS);
    assert_eq!(context.board.events, Vec::new());
    assert!(context.board.latest_seq > 0);

    Ok(())
}

#[tokio::test]
async fn the_context_lists_the_callers_own_stale_tasks_to_resume() -> TestResult {
    // Arrange: each account holds a task that went stale, and one that is
    // still active
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    for title in ["Mine", "Theirs", "Mine again", "Their live one", "Free"] {
        service
            .create_task_as_administrator(&own(PROJECT_KEY)?, &admin_task(title))
            .await?;
    }
    service
        .claim_task(project, &octocat(), 3, Some("studio"), false, None)
        .await?;
    service
        .claim_task(project, &octocat(), 1, Some("laptop"), false, None)
        .await?;
    service
        .claim_task(project, &hubot(), 2, Some("desk"), false, None)
        .await?;
    harness.clock.advance(STALE_AFTER_MS + 1);
    service
        .claim_task(project, &hubot(), 4, None, false, None)
        .await?;
    let numbers = |tasks: &[TaskSummary]| -> Vec<(u64, TaskState)> {
        tasks.iter().map(|task| (task.number, task.state)).collect()
    };

    // Act
    let octocat_context = service.context(project, "octocat").await?;
    let hubot_context = service.context(project, "HUBOT").await?;
    let stranger_context = service.context(project, "nobody").await?;

    // Assert: the owner resumes its own, in number order, and leaves the
    // other account's stale task and live claim under in progress
    assert_eq!(
        numbers(&octocat_context.resume),
        [(1, TaskState::Stale), (3, TaskState::Stale)]
    );
    assert_eq!(
        numbers(&octocat_context.board.in_progress),
        [(2, TaskState::Stale), (4, TaskState::InProgress)]
    );
    assert_eq!(octocat_context.more_resume, 0);
    assert_eq!(
        octocat_context.resume[0]
            .holder
            .as_ref()
            .and_then(|holder| holder.session.as_deref()),
        Some("laptop")
    );
    assert_eq!(
        numbers(&hubot_context.resume),
        [(2, TaskState::Stale)],
        "the login matches in any case, and only the account's own stale task counts"
    );
    assert_eq!(
        numbers(&hubot_context.board.in_progress),
        [
            (1, TaskState::Stale),
            (3, TaskState::Stale),
            (4, TaskState::InProgress)
        ]
    );
    assert_eq!(stranger_context.resume, Vec::new());
    assert_eq!(stranger_context.board.in_progress.len(), 4);

    Ok(())
}

#[tokio::test]
async fn the_context_cuts_the_tasks_to_resume_and_counts_what_it_left_out() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let stale = CONTEXT_GROUP_ROWS + 2;
    for index in 0..stale {
        service
            .create_task_as_administrator(&own(PROJECT_KEY)?, &admin_task(&format!("Task {index}")))
            .await?;
        service
            .claim_task(
                project,
                &octocat(),
                u64::try_from(index + 1).unwrap_or_default(),
                None,
                false,
                None,
            )
            .await?;
    }
    harness.clock.advance(STALE_AFTER_MS + 1);

    // Act
    let context = service.context(project, "octocat").await?;

    // Assert
    assert_eq!(context.resume.len(), CONTEXT_GROUP_ROWS);
    assert_eq!(context.more_resume, 2);
    assert_eq!(context.board.in_progress, Vec::new());
    assert_eq!(context.more_in_progress, 0);

    Ok(())
}

/// Returns the rank of a milestone at `position` whose effective position is
/// `effective`.
fn rank(effective: u64, position: u64) -> MilestoneRank {
    MilestoneRank {
        effective,
        position,
    }
}

#[test]
fn a_ready_task_the_roadmap_did_not_read_sorts_after_the_others() {
    // Arrange: #9 was created after the roadmap was read
    let order = ReadyOrder::Chain {
        at_least: false,
        holds_up: [(4, 1), (7, 3)].into_iter().collect(),
        length: 2,
        start: 7,
    };
    let mut ready: Vec<TaskSummary> = [9, 5, 4, 7]
        .into_iter()
        .map(|number| TaskSummary {
            spike_outcome: None,
            time_box_ends_at_ms: None,
            human_input: None,
            human_input_recorded: None,
            closed_at_ms: None,
            first_claimed_at_ms: None,
            blocked: None,
            broken: None,
            follows_up: None,
            holder: None,
            kind: TaskKind::Task,
            link: None,
            milestone: 1,
            number,
            repository: None,
            state: TaskState::Unclaimed,
            title: String::new(),
            updated_at_ms: TEST_NOW_MS,
            waits_on: None,
            waits_on_milestones: None,
        })
        .collect();

    let ranks = [(1, rank(1, 1))].into_iter().collect();

    // Act
    sort_ready(&mut ready, &order, &ranks);

    // Assert
    let numbers: Vec<u64> = ready.iter().map(|task| task.number).collect();
    assert_eq!(numbers, [7, 4, 5, 9]);
}

#[test]
fn ready_tasks_sort_by_their_milestones_effective_position_before_any_other_order() {
    // Arrange: #7 starts the longest chain under position 3; #12's
    // milestone is not read, so it counts last.
    let order = ReadyOrder::Chain {
        at_least: false,
        holds_up: [(7, 3), (5, 1)].into_iter().collect(),
        length: 2,
        start: 7,
    };
    let mut ready: Vec<TaskSummary> = [(12, 9), (7, 3), (8, 2), (5, 1), (4, 1), (3, 2)]
        .into_iter()
        .map(|(number, milestone)| TaskSummary {
            spike_outcome: None,
            time_box_ends_at_ms: None,
            human_input: None,
            human_input_recorded: None,
            closed_at_ms: None,
            first_claimed_at_ms: None,
            blocked: None,
            broken: None,
            follows_up: None,
            holder: None,
            kind: TaskKind::Task,
            link: None,
            milestone,
            number,
            repository: None,
            state: TaskState::Unclaimed,
            title: String::new(),
            updated_at_ms: TEST_NOW_MS,
            waits_on: None,
            waits_on_milestones: None,
        })
        .collect();
    let ranks = [(1, rank(2, 2)), (2, rank(1, 1)), (3, rank(3, 3))]
        .into_iter()
        .collect();
    let mut by_number = ready.clone();

    // Act
    sort_ready(&mut ready, &order, &ranks);
    sort_ready(&mut by_number, &ReadyOrder::Number, &ranks);

    // Assert
    let numbers: Vec<u64> = ready.iter().map(|task| task.number).collect();
    assert_eq!(numbers, [3, 8, 5, 4, 7, 12]);
    let numbers: Vec<u64> = by_number.iter().map(|task| task.number).collect();
    assert_eq!(numbers, [3, 8, 4, 5, 7, 12]);
}

/// Returns a harness whose project holds #1 under milestone 2 and, under
/// milestone 1, the chain #2, #4, #5 and #3, which holds up #6.
async fn chained_project() -> Result<Harness, SyncError> {
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_milestone(project, &octocat(), ("Docs", "", &[]), &[], (None, None))
        .await?;
    for (title, depends_on, milestone) in [
        ("Polish docs", vec![], 2),
        ("Write parser", vec![], 1),
        ("Draw sidebar", vec![], 1),
        ("Ship release", vec![2], 1),
        ("Announce launch", vec![4], 1),
        ("Tune colors", vec![3], 1),
    ] {
        service
            .create_task(
                project,
                &octocat(),
                &TaskRequest {
                    acceptance_criteria: vec!["It works".to_owned()],
                    depends_on,
                    milestone,
                    ..request(title, false)
                },
            )
            .await?;
    }

    Ok(harness)
}

/// The roadmap limits under which [`chained_project`] has more open tasks
/// than a roadmap reads.
const TOO_FEW_TO_READ: RoadmapLimits = RoadmapLimits {
    open_tasks: 3,
    ..RoadmapLimits::ANSWER
};

#[tokio::test]
async fn the_context_orders_what_is_ready_by_the_longest_chain_and_a_milestone_names_its_own()
-> TestResult {
    // Arrange: #2 starts the chain #2, #4, #5, and #3 holds up #6
    let harness = chained_project().await?;
    let service = &harness.service;
    let project = &harness.project;

    // Act
    let context = service.context(project, "octocat").await?;
    let too_many = service
        .context_within(project, "octocat", TOO_FEW_TO_READ)
        .await?;
    let oven = service.read_milestone(project, 1).await?;
    let docs = service.read_milestone(project, 2).await?;

    // Assert
    let ready: Vec<u64> = context
        .board
        .unclaimed
        .iter()
        .map(|task| task.number)
        .collect();
    assert_eq!(
        ready,
        [2, 3, 1],
        "the chain's start, then what holds up most"
    );
    assert_eq!(
        context.ready,
        ReadyOrder::Chain {
            at_least: false,
            holds_up: [(2, 2), (3, 1), (4, 1)].into_iter().collect(),
            length: 3,
            start: 2,
        }
    );
    assert_eq!(too_many.ready, ReadyOrder::TooMany);
    let by_number: Vec<u64> = too_many
        .board
        .unclaimed
        .iter()
        .map(|task| task.number)
        .collect();
    assert_eq!(by_number, [2, 3, 1]);
    assert_eq!(
        (oven.chain, oven.chain_length, oven.chain_passes_checkpoint),
        (vec![2, 4, 5], 3, false)
    );
    assert_eq!(
        (docs.chain, docs.chain_length, docs.chain_passes_checkpoint),
        (Vec::new(), 0, false)
    );

    Ok(())
}

/// Returns the figures of [`chained_project`] over a scope of `open` open
/// tasks, `ready` of them ready, whose waves hold `widths`.
fn chained_figures(open: u64, ready: u64, widths: [u64; 3]) -> Parallel {
    let wave_widths: Vec<WaveWidth> = widths
        .into_iter()
        .zip(0..)
        .map(|(tasks, wave)| WaveWidth { tasks, wave })
        .collect();
    let dependency = |task, depends_on| ChainDependency {
        depends_on,
        length_without: 2,
        task,
    };
    let waited_on = |number, holds_up| WaitedOn { holds_up, number };

    Parallel {
        chain_length: 3,
        chain_ties: false,
        most_waited_on: vec![waited_on(2, 2), waited_on(3, 1), waited_on(4, 1)],
        open,
        ready,
        sets_chain: vec![dependency(4, 2), dependency(5, 4)],
        widest_wave: wave_widths.first().copied(),
        wave_widths,
    }
}

#[tokio::test]
async fn the_context_and_a_milestone_say_how_much_work_can_run_at_once() -> TestResult {
    // Arrange: #2 starts the chain #2, #4, #5, and #3 holds up #6
    let harness = chained_project().await?;
    let service = &harness.service;
    let project = &harness.project;

    // Act
    let context = service.context(project, "octocat").await?;
    let too_many = service
        .context_within(project, "octocat", TOO_FEW_TO_READ)
        .await?;
    let oven = service.read_milestone(project, 1).await?;
    let docs = service.read_milestone(project, 2).await?;

    // Assert
    assert_eq!(
        context.parallel,
        ParallelWork::Derived {
            at_least: false,
            figures: chained_figures(6, 3, [3, 2, 1]),
        }
    );
    assert_eq!(too_many.parallel, ParallelWork::Unread);
    assert_eq!(oven.parallel, Some(chained_figures(5, 2, [2, 2, 1])));
    assert_eq!(
        docs.parallel
            .map(|figures| (figures.open, figures.sets_chain)),
        Some((1, Vec::new()))
    );

    Ok(())
}

/// Returns what `service` answers as the tasks ready to take of the test
/// project within `limits`, over the overview the context reads.
async fn ready_tasks_of(harness: &Harness, limits: RoadmapLimits) -> Result<ReadyTasks, SyncError> {
    let service = &harness.service;
    let staleness = service.staleness();
    let overview = service
        .store
        .overview(&harness.project, CONTEXT_CLOSED_TASKS, 0, staleness)
        .await?;

    service
        .ready_tasks(&harness.project, &overview, staleness, limits)
        .await
}

#[tokio::test]
async fn ready_tasks_are_the_unclaimed_tasks_that_wait_on_nothing_in_the_contexts_order()
-> TestResult {
    // Arrange: #2 starts the chain #2, #4, #5; #3 holds up #6; #7 is held,
    // and #8 is a checkpoint
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    for (title, kind, depends_on, claim) in [
        ("Polish docs", TaskKind::Task, vec![], false),
        ("Write parser", TaskKind::Task, vec![], false),
        ("Draw sidebar", TaskKind::Task, vec![], false),
        ("Ship release", TaskKind::Task, vec![2], false),
        ("Announce launch", TaskKind::Task, vec![4], false),
        ("Tune colors", TaskKind::Task, vec![3], false),
        ("Fix crash", TaskKind::Task, vec![], true),
        ("Plan the next release", TaskKind::Checkpoint, vec![], false),
    ] {
        service
            .create_task(
                project,
                &octocat(),
                &TaskRequest {
                    acceptance_criteria: vec!["It works".to_owned()],
                    claim,
                    depends_on,
                    kind,
                    ..request(title, claim)
                },
            )
            .await?;
    }

    // Act
    let ready = ready_tasks_of(&harness, RoadmapLimits::ANSWER).await?;
    let context = service.context(project, "octocat").await?;

    // Assert
    let numbers: Vec<u64> = ready.tasks.iter().map(|task| task.number).collect();
    assert_eq!(numbers, [2, 3, 1]);
    assert_eq!(ready.tasks, context.board.unclaimed);
    assert_eq!(ready.order, context.ready);
    assert_eq!(ready.ranks, [(1, rank(1, 1))].into_iter().collect());

    Ok(())
}

#[tokio::test]
async fn ready_tasks_are_not_cut_where_the_context_cuts_them() -> TestResult {
    // Arrange: more tasks are ready than the context lists
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let ready_count = CONTEXT_GROUP_ROWS + 3;
    for number in 0..ready_count {
        service
            .create_task_as_administrator(
                &own(PROJECT_KEY)?,
                &admin_task(&format!("Open {number}")),
            )
            .await?;
    }

    // Act: a roadmap read within these limits would answer `TooMany`
    let ready = ready_tasks_of(
        &harness,
        RoadmapLimits {
            open_tasks: 0,
            ..RoadmapLimits::ANSWER
        },
    )
    .await?;
    let context = service.context(project, "octocat").await?;

    // Assert
    assert_eq!(ready.tasks.len(), ready_count);
    assert_eq!(context.board.unclaimed.len(), CONTEXT_GROUP_ROWS);
    assert_eq!(
        context.board.unclaimed[..],
        ready.tasks[..CONTEXT_GROUP_ROWS]
    );
    assert_eq!(context.more_unclaimed, 3);
    assert_eq!(
        ready.order,
        ReadyOrder::Number,
        "no task waits, so no roadmap is read"
    );
    assert_eq!(
        ready.parallel,
        ParallelWork::Unread,
        "more open tasks than a roadmap reads, so nothing says they all run at once"
    );
    assert_eq!(
        context.parallel,
        ParallelWork::Independent {
            open: super::count(ready_count),
        }
    );

    Ok(())
}

#[tokio::test]
async fn a_chain_through_an_open_checkpoint_is_at_least_its_length_in_the_context_and_a_milestone()
-> TestResult {
    // Arrange: #1, the checkpoint #2, and #3 are a chain
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    for (title, kind, depends_on, milestone) in [
        ("Load", TaskKind::Task, vec![], 1),
        ("Plan the release", TaskKind::Checkpoint, vec![1], 1),
        ("Ship the release", TaskKind::Task, vec![2], 1),
    ] {
        service
            .create_task(
                project,
                &octocat(),
                &TaskRequest {
                    acceptance_criteria: vec!["It works".to_owned()],
                    depends_on,
                    kind,
                    milestone,
                    ..request(title, false)
                },
            )
            .await?;
    }

    // Act
    let through = service.context(project, "octocat").await?;
    let milestone = service.read_milestone(project, 1).await?;

    // Assert
    assert_eq!(
        through.ready,
        ReadyOrder::Chain {
            at_least: true,
            holds_up: [(1, 2), (2, 1)].into_iter().collect(),
            length: 3,
            start: 1,
        }
    );
    assert_eq!(
        (
            milestone.chain,
            milestone.chain_length,
            milestone.chain_passes_checkpoint
        ),
        (vec![1, 2, 3], 3, true)
    );

    Ok(())
}

#[tokio::test]
async fn the_context_orders_by_number_when_no_task_waits_on_another() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    for title in ["Polish docs", "Write parser", "Sign the vendor contract"] {
        service
            .create_task(project, &octocat(), &request(title, false))
            .await?;
    }
    service
        .set_task_blocked(
            project,
            &octocat(),
            3,
            (Some("Waits on the vendor"), None),
            Named::default(),
            None,
        )
        .await?;

    // Act
    let context = service.context(project, "octocat").await?;
    let milestone = service.read_milestone(project, 1).await?;

    // Assert
    assert_eq!(context.ready, ReadyOrder::Number);
    assert_eq!(context.parallel, ParallelWork::Independent { open: 3 });
    assert_eq!(context.blocked.len(), 1);
    assert_eq!(
        (
            milestone.blocked,
            milestone.parallel.map(|figures| figures.open)
        ),
        (1, Some(3))
    );

    Ok(())
}

/// A model whose vectors place the text of the tests by what it is about:
/// sign-in work, or anything else.
struct Topics;
#[async_trait]
impl Embedder for Topics {
    fn model(&self) -> &'static str {
        "topics@1"
    }

    async fn embed(&self, text: &str) -> Result<Vec<f32>, EmbedError> {
        let text = text.to_lowercase();
        let about_signing_in = ["login", "sign-in", "password"]
            .iter()
            .any(|word| text.contains(word));

        Ok(if about_signing_in {
            vec![1.0, 0.0]
        } else {
            vec![0.0, 1.0]
        })
    }
}

/// A model that fails on every text.
struct Failing;
#[async_trait]
impl Embedder for Failing {
    fn model(&self) -> &'static str {
        "failing@1"
    }

    async fn embed(&self, _text: &str) -> Result<Vec<f32>, EmbedError> {
        Err(EmbedError)
    }
}

/// A model that places texts as [`Topics`] does but fails on those that
/// say `poison`.
struct Picky;
#[async_trait]
impl Embedder for Picky {
    fn model(&self) -> &'static str {
        Topics.model()
    }

    async fn embed(&self, text: &str) -> Result<Vec<f32>, EmbedError> {
        if text.contains("poison") {
            Err(EmbedError)
        } else {
            Topics.embed(text).await
        }
    }
}

/// Returns a harness whose searches embed with `model`, and the engine.
async fn embedding(model: Arc<dyn Embedder>) -> Result<(Harness, Arc<Engine>), SyncError> {
    let engine = Arc::new(Engine::new(model));
    let queries = Arc::new(Queries::loading(Duration::from_secs(10)));
    queries.ready(Arc::clone(&engine));

    Ok((Harness::embedding(queries).await?, engine))
}

#[tokio::test]
async fn search_ranks_by_meaning_too_once_the_query_and_the_tasks_have_vectors() -> TestResult {
    // Arrange
    let (harness, engine) = embedding(Arc::new(Topics)).await?;
    let service = &harness.service;
    let project = &harness.project;
    for title in ["Login rate limit", "Release notes", "Reset a password"] {
        service
            .create_task(project, &octocat(), &request(title, false))
            .await?;
    }
    embed_pending(harness.store.as_ref(), &engine).await?;

    // Act
    let answer = service
        .search(
            project,
            "sign-in throttling",
            (Scope::All, None, None),
            None,
        )
        .await?;

    // Assert
    let ranked: Vec<(u64, bool, usize)> = answer
        .value
        .hits
        .iter()
        .map(|hit| (hit.task.number, hit.close, hit.matched))
        .collect();
    assert_eq!(ranked, [(3, true, 0), (1, true, 0)]);
    assert_eq!(answer.value.word_match_only, None);

    Ok(())
}

#[tokio::test]
async fn a_model_that_fails_leaves_the_search_to_word_match_and_says_so() -> TestResult {
    // Arrange
    let (harness, _) = embedding(Arc::new(Failing)).await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_task(project, &octocat(), &request("Login rate limit", false))
        .await?;

    // Act
    let answer = service
        .search(project, "login", (Scope::All, None, None), None)
        .await?;

    // Assert
    assert_eq!(answer.value.hits.len(), 1);
    assert!(!answer.value.hits[0].close);
    assert_eq!(answer.value.word_match_only, Some(Unavailable::Failed));

    Ok(())
}

/// Embeds every task of `store` that waits for a vector, as the background
/// worker does, and stores each vector.
async fn embed_pending(store: &dyn Store, engine: &Engine) -> Result<(), SyncError> {
    let mut after = None;
    loop {
        let pending = store
            .pending_embeddings(engine.model(), after.as_ref(), 32)
            .await?;
        let Some(last) = pending.last() else {
            return Ok(());
        };
        after = Some(last.position.clone());
        for task in pending {
            let vector = engine
                .embed(task.source.text(), Duration::from_secs(10))
                .await
                .map_err(|_| SyncError::Internal("embedding failed".into()))?;
            store
                .store_embedding(&task, engine.model(), &vector)
                .await?;
        }
    }
}

/// Embeds every task of `harness` that waits for a vector.
async fn embed_waiting(harness: &Harness, engine: Arc<Engine>) -> Result<(), SyncError> {
    embed_pending(harness.store.as_ref(), &engine).await
}

/// The numbers a created task lists as possibly related.
fn related_numbers(created: &super::CreatedTask) -> Vec<u64> {
    created.related.iter().map(|task| task.number).collect()
}

#[tokio::test]
async fn a_created_task_lists_the_open_tasks_close_in_meaning_and_is_never_refused_for_them()
-> TestResult {
    // Arrange
    let (harness, engine) = embedding(Arc::new(Topics)).await?;
    let service = &harness.service;
    let project = &harness.project;
    let held = service
        .create_task(project, &octocat(), &request("Login rate limit", true))
        .await?;
    for title in ["Release notes", "Reset a password", "Sign-in audit log"] {
        service
            .create_task(project, &octocat(), &request(title, false))
            .await?;
    }
    service
        .finish_task(
            project,
            &octocat(),
            1,
            &held.claim_id.unwrap_or_default(),
            ("Done", None, false, None),
            None,
        )
        .await?;
    embed_waiting(&harness, engine).await?;
    let mut named = request("Throttle sign-in attempts", false);
    named.not_duplicates = vec![3];
    let mut linked = request("Tighten password policy", false);
    linked.depends_on = vec![4];

    // Act
    let created = service
        .create_task(project, &octocat(), &request("Throttle login", false))
        .await?;
    let with_named = service.create_task(project, &octocat(), &named).await?;
    let with_linked = service.create_task(project, &octocat(), &linked).await?;

    // Assert
    assert_eq!(related_numbers(&created), [4, 3]);
    assert_eq!(related_numbers(&with_named), [4]);
    assert_eq!(related_numbers(&with_linked), [3]);
    assert_eq!(created.related[0].title, "Sign-in audit log");
    assert_eq!(created.related[0].reason, Reason::CloseInMeaning);
    assert_eq!(created.unchecked, 0);

    Ok(())
}

#[tokio::test]
async fn a_call_compares_its_tasks_with_each_other_and_with_the_open_tasks() -> TestResult {
    // Arrange
    let (harness, engine) = embedding(Arc::new(Topics)).await?;
    let service = &harness.service;
    let project = &harness.project;
    for title in ["Release notes", "Reset a password"] {
        service
            .create_task(project, &octocat(), &request(title, false))
            .await?;
    }
    embed_waiting(&harness, Arc::clone(&engine)).await?;
    let planned = |title: &str| PlannedRequest {
        depends_on_new: Vec::new(),
        request: request(title, false),
    };

    // Act
    let created = service
        .create_tasks(
            project,
            &octocat(),
            &[
                planned("Throttle login"),
                planned("Audit sign-in"),
                planned("Write the release post"),
            ],
        )
        .await?;
    embed_waiting(&harness, engine).await?;
    let again = service
        .create_tasks(project, &octocat(), &[planned("Rotate passwords")])
        .await?;

    // Assert
    let lists: Vec<Vec<u64>> = created.iter().map(related_numbers).collect();
    assert_eq!(lists, [vec![4, 2], vec![3, 2], vec![1]]);
    assert_eq!(related_numbers(&again[0]), [4, 3, 2]);

    Ok(())
}

#[tokio::test]
async fn a_task_ordered_with_a_new_one_through_other_tasks_is_never_listed() -> TestResult {
    // Arrange
    let (harness, engine) = embedding(Arc::new(Topics)).await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_task(project, &octocat(), &request("Reset a password", false))
        .await?;
    let throttle = TaskRequest {
        depends_on: vec![1],
        ..request("Throttle login", false)
    };
    service.create_task(project, &octocat(), &throttle).await?;
    embed_waiting(&harness, Arc::clone(&engine)).await?;
    let audit = TaskRequest {
        depends_on: vec![2],
        ..request("Audit sign-in", false)
    };
    let planned = |title: &str, depends_on_new: &[u64]| PlannedRequest {
        depends_on_new: depends_on_new.to_vec(),
        request: request(title, false),
    };

    // Act
    let after_a_chain = service.create_task(project, &octocat(), &audit).await?;
    let chain = service
        .create_tasks(
            project,
            &octocat(),
            &[
                planned("Lock out after failed logins", &[]),
                planned("Email a sign-in alert", &[1]),
                planned("Expire login sessions", &[2]),
                planned("Rotate passwords", &[]),
            ],
        )
        .await?;

    // Assert
    assert_eq!(
        related_numbers(&after_a_chain),
        Vec::<u64>::new(),
        "#2 is its dependency and #1 is #2's"
    );
    let lists: Vec<Vec<u64>> = chain.iter().map(related_numbers).collect();
    assert_eq!(
        lists,
        [vec![7, 2, 1], vec![7, 2, 1], vec![7, 2, 1], vec![6, 5, 4]],
        "@1 and @3 are ordered through @2, and @4 by nothing"
    );

    Ok(())
}

#[tokio::test]
async fn a_model_that_is_off_or_fails_never_stops_a_creation_and_titles_still_list_tasks()
-> TestResult {
    // Arrange
    let off = Harness::new().await?;
    let (failing, _) = embedding(Arc::new(Failing)).await?;
    let loading = Harness::embedding(Arc::new(Queries::loading(Duration::from_secs(10)))).await?;

    for harness in [&off, &failing, &loading] {
        // Act
        let created = harness
            .service
            .create_task(
                &harness.project,
                &octocat(),
                &request("Reconnect the relay at once", true),
            )
            .await?;
        let call = harness
            .service
            .create_tasks(
                &harness.project,
                &octocat(),
                &[PlannedRequest {
                    depends_on_new: Vec::new(),
                    request: request(
                        "Wait a growing delay between relay reconnect attempts",
                        false,
                    ),
                }],
            )
            .await?;

        // Assert
        assert_eq!(created.related, Vec::new());
        assert_eq!(created.unchecked, 0, "no open task to compare");
        assert_eq!(
            call[0].related,
            [Related {
                number: 1,
                reason: Reason::SharesWords(vec!["relay".to_owned(), "reconnect".to_owned()]),
                title: "Reconnect the relay at once".to_owned(),
            }]
        );
        assert_eq!(call[0].unchecked, 1);
    }

    Ok(())
}

#[tokio::test]
async fn a_task_without_a_vector_yet_is_compared_by_title() -> TestResult {
    // Arrange
    let (harness, _) = embedding(Arc::new(Topics)).await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_task(
            project,
            &octocat(),
            &request("Reconnect the relay at once", false),
        )
        .await?;

    // Act
    let created = service
        .create_task(
            project,
            &octocat(),
            &request(
                "Wait a growing delay between relay reconnect attempts",
                false,
            ),
        )
        .await?;

    // Assert
    assert_eq!(related_numbers(&created), [1]);
    assert_eq!(created.unchecked, 1, "#1 has no vector yet");

    Ok(())
}

/// Files and finishes a spike titled `title` as `octocat`, with `findings`
/// and the outcome `outcome`, and returns its number.
async fn finished_spike(
    harness: &Harness,
    title: &str,
    (findings, outcome): (&str, SpikeOutcome),
) -> Result<u64, SyncError> {
    let spike = TaskRequest {
        acceptance_criteria: Vec::new(),
        kind: TaskKind::Spike,
        spike: ag_sync_types::spike::Draft {
            hypothesis: Some("Limits per address stop the guessing".to_owned()),
            out_of_scope: Vec::new(),
            signal: Some("The guesses per hour drop".to_owned()),
            time_box_hours: Some(4),
        },
        ..request(title, true)
    };
    let created = harness
        .service
        .create_task(&harness.project, &octocat(), &spike)
        .await?;
    harness
        .service
        .finish_task(
            &harness.project,
            &octocat(),
            created.task.number,
            &created.claim_id.unwrap_or_default(),
            (findings, None, false, Some(outcome)),
            None,
        )
        .await?;

    Ok(created.task.number)
}

#[tokio::test]
async fn a_created_task_close_in_meaning_to_a_finished_spike_lists_it_as_a_prior_finding()
-> TestResult {
    // Arrange
    let (harness, engine) = embedding(Arc::new(Topics)).await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_task(project, &octocat(), &request("Document the build", false))
        .await?;
    let refuted = finished_spike(
        &harness,
        "Throttle login attempts by address",
        (
            "Per-address limits locked out whole offices.\nSecond line.",
            SpikeOutcome::Refuted,
        ),
    )
    .await?;
    finished_spike(
        &harness,
        "Cache release notes",
        ("The cache made no difference.", SpikeOutcome::Inconclusive),
    )
    .await?;
    embed_waiting(&harness, Arc::clone(&engine)).await?;
    let following = TaskRequest {
        follows_up: Some(refuted),
        ..request("Audit sign-in", false)
    };

    // Act
    let created = service
        .create_task(project, &octocat(), &request("Rate limit the login", false))
        .await?;
    let followed = service.create_task(project, &octocat(), &following).await?;
    let planned = service
        .create_tasks(
            project,
            &octocat(),
            &[PlannedRequest {
                depends_on_new: Vec::new(),
                request: request("Reset a password", false),
            }],
        )
        .await?;
    let unrelated = service
        .create_task(project, &octocat(), &request("Write a changelog", false))
        .await?;

    // Assert
    assert_eq!(
        created.prior_findings,
        [related::Prior {
            basis: related::Basis::Spike {
                findings: "Per-address limits locked out whole offices.".to_owned(),
                outcome: SpikeOutcome::Refuted,
            },
            number: refuted,
            reason: Reason::CloseInMeaning,
            title: "Throttle login attempts by address".to_owned(),
        }]
    );
    assert_eq!(planned[0].prior_findings, created.prior_findings);
    assert_eq!(
        followed.prior_findings,
        Vec::<related::Prior>::new(),
        "the spike the task follows up is settled by its request"
    );
    assert_eq!(
        unrelated
            .prior_findings
            .iter()
            .map(|spike| (spike.number, spike.basis.clone()))
            .collect::<Vec<_>>(),
        [(
            3,
            related::Basis::Spike {
                findings: "The cache made no difference.".to_owned(),
                outcome: SpikeOutcome::Inconclusive
            }
        )],
        "a task about something else lists the spike of its own topic"
    );
    assert!(
        related_numbers(&created).is_empty(),
        "no open task is related"
    );

    Ok(())
}

#[tokio::test]
async fn a_store_that_cannot_list_the_finished_spikes_leaves_the_prior_findings_out() -> TestResult
{
    // Arrange
    let (harness, engine) = embedding(Arc::new(Topics)).await?;
    harness
        .service
        .create_task(
            &harness.project,
            &octocat(),
            &request("Document the build", false),
        )
        .await?;
    finished_spike(
        &harness,
        "Throttle login attempts",
        ("It locked out offices.", SpikeOutcome::Refuted),
    )
    .await?;
    embed_waiting(&harness, engine).await?;
    let created = harness
        .service
        .create_task(
            &harness.project,
            &octocat(),
            &request("Rate limit the login", false),
        )
        .await?;
    let entry = harness
        .store
        .task(&harness.project, created.task.number, Some(0))
        .await?
        .entry;
    let settled = vec![super::Settled {
        call: BTreeSet::new(),
        entry: &entry,
        excluded: BTreeSet::new(),
    }];

    // Act
    let lists = harness.service.related(&own("nowhere")?, settled).await;

    // Assert
    assert_eq!(created.prior_findings.len(), 1);
    assert_eq!(lists, [related::Listing::default()]);

    Ok(())
}

#[tokio::test]
async fn a_task_is_never_listed_for_itself_or_for_its_siblings_even_with_vectors() -> TestResult {
    // Arrange
    let (harness, engine) = embedding(Arc::new(Topics)).await?;
    let service = &harness.service;
    let project = &harness.project;
    for title in ["Reset a password", "Throttle login", "Audit sign-in"] {
        service
            .create_task(project, &octocat(), &request(title, false))
            .await?;
    }
    embed_waiting(&harness, engine).await?;
    let entry = harness.store.task(project, 2, Some(0)).await?.entry;
    let settled = |excluded: &[u64]| {
        vec![super::Settled {
            call: BTreeSet::new(),
            entry: &entry,
            excluded: excluded.iter().copied().collect(),
        }]
    };

    // Act
    let open = service.related(project, settled(&[])).await;
    let without_sibling = service.related(project, settled(&[3])).await;

    // Assert
    let numbers = |lists: Vec<related::Listing>| -> Vec<Vec<u64>> {
        lists
            .iter()
            .map(|listing| listing.related.iter().map(|task| task.number).collect())
            .collect()
    };
    assert_eq!(
        numbers(open),
        [vec![3, 1]],
        "the task is not in its own list"
    );
    assert_eq!(numbers(without_sibling), [vec![1]]);

    Ok(())
}

#[tokio::test]
async fn a_task_that_follows_up_a_checkpoint_does_not_list_it_as_related() -> TestResult {
    // Arrange
    let (harness, engine) = embedding(Arc::new(Topics)).await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_task(project, &octocat(), &request("Reset a password", false))
        .await?;
    let checkpoint = TaskRequest {
        kind: TaskKind::Checkpoint,
        ..request("Plan login hardening", true)
    };
    service
        .create_task(project, &octocat(), &checkpoint)
        .await?;
    embed_waiting(&harness, engine).await?;
    let following = TaskRequest {
        follows_up: Some(2),
        ..request("Audit sign-in", false)
    };

    // Act
    let control = service
        .create_task(project, &octocat(), &request("Throttle login", false))
        .await?;
    let created = service.create_task(project, &octocat(), &following).await?;

    // Assert
    assert_eq!(related_numbers(&control), [2, 1]);
    assert_eq!(related_numbers(&created), [1]);

    Ok(())
}

#[tokio::test]
async fn a_text_the_model_fails_on_leaves_only_its_own_list_out() -> TestResult {
    // Arrange
    let (harness, engine) = embedding(Arc::new(Picky)).await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_task(project, &octocat(), &request("Reset a password", false))
        .await?;
    embed_waiting(&harness, engine).await?;
    let planned = |title: &str| PlannedRequest {
        depends_on_new: Vec::new(),
        request: request(title, false),
    };

    // Act
    let created = service
        .create_tasks(
            project,
            &octocat(),
            &[planned("Throttle login"), planned("Taste the poison")],
        )
        .await?;

    // Assert
    let lists: Vec<Vec<u64>> = created.iter().map(related_numbers).collect();
    assert_eq!(lists, [vec![1], Vec::new()]);
    let unchecked: Vec<usize> = created.iter().map(|task| task.unchecked).collect();
    assert_eq!(
        unchecked,
        [1, 2],
        "@2 has no vector, and @2 none to compare"
    );

    Ok(())
}

#[tokio::test]
async fn without_the_open_dependencies_a_task_leaves_out_its_whole_call() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    harness
        .service
        .create_task(
            &harness.project,
            &octocat(),
            &request("Relay reconnect retry", false),
        )
        .await?;
    let entry = harness
        .store
        .task(&harness.project, 1, Some(0))
        .await?
        .entry;
    let open = |number: u64, title: &str| related::Open {
        number,
        title: title.to_owned(),
        vector: None,
    };
    let neighbors = |graph| super::Neighbors {
        common: BTreeSet::new(),
        finished: Vec::new(),
        graph,
        open: vec![
            open(7, "Relay reconnect backoff"),
            open(8, "Relay reconnect jitter"),
        ],
        reviews: BTreeSet::new(),
        spikes: 0,
        vectors_read: true,
    };
    let settled = || super::Settled {
        call: BTreeSet::from([1, 8]),
        entry: &entry,
        excluded: BTreeSet::new(),
    };
    let graph = OpenGraph {
        edges: Vec::new(),
        tasks: BTreeSet::from([1, 7, 8]),
    };

    // Act
    let without_graph = neighbors(None).list(settled(), None);
    let with_graph = neighbors(Some(graph)).list(settled(), Some(&[1.0, 0.0]));

    // Assert
    let numbers = |list: &[Related]| -> Vec<u64> { list.iter().map(|task| task.number).collect() };
    assert_eq!(numbers(&without_graph.related), [7]);
    assert_eq!(without_graph.unchecked, 1);
    assert_eq!(numbers(&with_graph.related), [8, 7]);
    assert_eq!(with_graph.unchecked, 2, "neither open task has a vector");

    Ok(())
}

#[tokio::test]
async fn without_the_open_dependencies_the_embedded_tasks_are_compared_by_meaning() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let planned = |title: &str| PlannedRequest {
        depends_on_new: Vec::new(),
        request: request(title, false),
    };
    let call = harness
        .service
        .create_tasks(
            &harness.project,
            &octocat(),
            &[planned("Throttle login"), planned("Throttle sign-in")],
        )
        .await?;
    let entry = harness
        .store
        .task(&harness.project, call[0].task.number, Some(0))
        .await?
        .entry;
    let embedded = |number: u64, title: &str, vector: Vec<f32>| related::Embedded {
        number,
        title: title.to_owned(),
        vector,
    };
    let neighbors = super::Neighbors::new(
        None,
        Some(vec![
            embedded(7, "Rate limit login attempts", vec![1.0, 0.0]),
            embedded(8, "Release notes", vec![0.0, 1.0]),
            embedded(call[1].task.number, "Throttle sign-in", vec![0.0, 1.0]),
        ]),
        BTreeMap::from([(call[1].task.number, vec![1.0, 0.0])]),
        (Vec::new(), ReviewFound::default()),
    );
    let settled = super::Settled {
        call: BTreeSet::from([call[1].task.number]),
        entry: &entry,
        excluded: BTreeSet::new(),
    };

    // Act
    let listing = neighbors.list(settled, Some(&[1.0, 0.0]));

    // Assert
    assert!(neighbors.graph.is_none());
    let pool: Vec<(u64, Option<Vec<f32>>)> = neighbors
        .open
        .iter()
        .map(|task| (task.number, task.vector.clone()))
        .collect();
    assert_eq!(
        pool,
        [
            (7, Some(vec![1.0, 0.0])),
            (8, Some(vec![0.0, 1.0])),
            (2, Some(vec![1.0, 0.0])),
        ],
        "only the embedded tasks, a task of the call with its own vector"
    );
    assert_eq!(
        listing.related,
        [Related {
            number: 7,
            reason: Reason::CloseInMeaning,
            title: "Rate limit login attempts".to_owned(),
        }],
        "the other task of the call is left out"
    );
    assert_eq!(listing.unchecked, 0, "meaning was compared");

    Ok(())
}

#[tokio::test]
async fn a_store_that_cannot_answer_leaves_the_related_lists_out() -> TestResult {
    // Arrange
    let (harness, _) = embedding(Arc::new(Topics)).await?;
    let created = harness
        .service
        .create_task(
            &harness.project,
            &octocat(),
            &request("Login rate limit", false),
        )
        .await?;
    let elsewhere = own("nowhere")?;
    let entry = harness
        .store
        .task(&harness.project, 1, Some(0))
        .await?
        .entry;
    let settled = vec![super::Settled {
        call: BTreeSet::new(),
        entry: &entry,
        excluded: BTreeSet::new(),
    }];

    // Act
    let lists = harness.service.related(&elsewhere, settled).await;

    // Assert
    assert_eq!(created.related, Vec::new());
    assert_eq!(lists, [related::Listing::default()]);

    Ok(())
}

#[tokio::test]
async fn search_answers_matches_with_the_first_line_of_their_brief() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_task(project, &octocat(), &request("Login rate limit", false))
        .await?;
    service
        .create_task_as_administrator(&own(PROJECT_KEY)?, &admin_task("Login page"))
        .await?;

    // Act
    harness.clock.advance(3);
    let hits = service
        .search(project, "login", (Scope::Open, None, None), None)
        .await?;
    let refused = service
        .search(project, "", (Scope::All, None, None), None)
        .await;

    // Assert
    assert_eq!(hits.read_at_ms, TEST_NOW_MS + 3);
    let found: Vec<(u64, &str)> = hits
        .value
        .hits
        .iter()
        .map(|hit| (hit.task.number, hit.brief_line.as_str()))
        .collect();
    assert_eq!(found, [(2, ""), (1, "Goal of Login rate limit")]);
    let why: Vec<(usize, usize, usize)> = hits
        .value
        .hits
        .iter()
        .map(|hit| (hit.matched, hit.in_title, hit.words))
        .collect();
    assert_eq!(why, [(1, 1, 1), (1, 1, 1)]);
    assert_eq!(hits.value.word_match_only, Some(Unavailable::Off));
    assert!(invalid(refused, "query must be 1 to 200 characters"));

    Ok(())
}

#[tokio::test]
async fn a_claim_says_what_it_waits_on_and_a_finish_what_it_made_ready() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    for title in ["Lay the base", "Build on it", "Ship it"] {
        service
            .create_task(project, &octocat(), &request(title, false))
            .await?;
    }
    let depend = |add: Vec<u64>| DependencyChange {
        add,
        remove: Vec::new(),
    };
    service
        .edit_task_dependencies(project, &octocat(), 2, (depend(vec![1]), None))
        .await?;
    service
        .edit_task_dependencies(project, &octocat(), 3, (depend(vec![2]), None))
        .await?;

    // Act
    let waiting = service
        .claim_task(project, &octocat(), 2, Some("stack"), false, None)
        .await?;
    let finished = service
        .finish_task(
            project,
            &octocat(),
            2,
            &waiting.claim_id,
            ("Built", None, false, None),
            None,
        )
        .await?;
    let free = service
        .claim_task(project, &hubot(), 3, None, false, None)
        .await?;

    // Assert
    let numbers =
        |tasks: &[TaskSummary]| -> Vec<u64> { tasks.iter().map(|task| task.number).collect() };
    assert_eq!(numbers(&waiting.waits_on), [1]);
    assert_eq!(numbers(&finished.still_open), [1]);
    assert_eq!(numbers(&finished.ready), [3]);
    assert_eq!(free.waits_on, Vec::new(), "a done dependency is met");

    Ok(())
}

#[tokio::test]
async fn a_new_dependency_answers_what_it_costs_on_the_task_it_names() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let edge = |task, depends_on| Edge { depends_on, task };
    service
        .create_task(project, &octocat(), &request("Lay the base", false))
        .await?;

    // Act: #2 waits on #1; #3 on #2 and #4 on #3 in one call; then #4 on #1.
    let created = service
        .create_task(
            project,
            &octocat(),
            &TaskRequest {
                depends_on: vec![1],
                ..request("Build on it", false)
            },
        )
        .await?;
    let call = service
        .create_tasks(
            project,
            &octocat(),
            &[
                PlannedRequest {
                    depends_on_new: Vec::new(),
                    request: TaskRequest {
                        depends_on: vec![2],
                        ..request("Ship it", false)
                    },
                },
                planned("Announce the release", &[1]),
            ],
        )
        .await?;
    let edited = service
        .edit_task_dependencies(
            project,
            &octocat(),
            4,
            (
                DependencyChange {
                    add: vec![1],
                    remove: Vec::new(),
                },
                None,
            ),
        )
        .await?;

    // Assert
    assert_eq!(
        created.costs,
        [Cost::Lengthens {
            edge: edge(2, 1),
            now: 2,
            was: 1,
        }]
    );
    let costs: Vec<Vec<Cost>> = call.into_iter().map(|created| created.costs).collect();
    assert_eq!(
        costs,
        [
            vec![Cost::Lengthens {
                edge: edge(3, 2),
                now: 4,
                was: 2,
            }],
            vec![Cost::Lengthens {
                edge: edge(4, 3),
                now: 4,
                was: 2,
            }],
        ]
    );
    assert_eq!(
        edited.costs,
        [Cost::Implied {
            by: 3,
            edge: edge(4, 1),
        }]
    );
    assert_eq!(edited.detail.task.depends_on, Some(vec![1, 3]));

    Ok(())
}

#[tokio::test]
async fn agents_create_claim_note_finish_and_release() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;

    // Act
    let created = service
        .create_task(project, &octocat(), &request("Add search", true))
        .await?;
    let unclaimed = service
        .create_task(project, &octocat(), &request("Write docs", false))
        .await?;
    let claim_id = created.claim_id.clone().unwrap_or_default();
    let seq = service
        .add_note(
            project,
            &octocat(),
            1,
            &format!(" {claim_id} "),
            ("Halfway", None),
        )
        .await?;
    let finished = service
        .finish_task(
            project,
            &octocat(),
            1,
            &claim_id,
            (
                "Added search",
                Some("https://example.com/pull/1"),
                false,
                None,
            ),
            None,
        )
        .await?;
    let claimed = service
        .claim_task(project, &hubot(), 2, Some("docs"), false, None)
        .await?;
    let released = service
        .release_task(project, &hubot(), 2, &claimed.claim_id, Some(" "))
        .await?;
    let changes = service.changes(project, 0, None).await?;

    // Assert
    assert_eq!(claim_id, format!("clm_{}", "01".repeat(16)));
    assert_eq!(created.task.state, TaskState::InProgress);
    assert_eq!(unclaimed.claim_id, None);
    assert_eq!(unclaimed.task.state, TaskState::Unclaimed);
    assert_eq!(seq.seq, 5);
    assert_eq!(finished.task.state, TaskState::Done);
    assert_eq!(
        finished.task.result_url.as_deref(),
        Some("https://example.com/pull/1")
    );
    assert_eq!(claimed.claim_id, format!("clm_{}", "02".repeat(16)));
    assert_eq!(claimed.replaced, None);
    assert_eq!(released.state, TaskState::Unclaimed);
    let last = changes.0.last().cloned();
    assert_eq!(
        last.map(|event| (event.kind, event.body)),
        Some((EventKind::ClaimReleased, None))
    );
    assert_eq!(changes.1, 8);

    Ok(())
}

#[tokio::test]
async fn takeovers_name_the_holder_they_replaced() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_task(project, &octocat(), &request("Add search", true))
        .await?;
    harness.clock.advance(STALE_AFTER_MS + 1);

    // Act
    let refused = service
        .claim_task(project, &hubot(), 1, None, true, None)
        .await;
    service
        .set_decision(
            project,
            "takeover",
            &crate::body::SetStandingDecision {
                actor: actor(),
                text: "Agents may take over.".to_owned(),
            },
        )
        .await?;
    let taken = service
        .claim_task(project, &hubot(), 1, None, true, None)
        .await?;

    // Assert
    assert!(matches!(
        refused,
        Err(SyncError::Refused(Refusal::TaskHeld {
            needs_decision: true,
            ..
        }))
    ));
    assert_eq!(
        taken.replaced.map(|holder| holder.github_login),
        Some("octocat".to_owned())
    );
    assert_eq!(
        taken.task.holder.map(|holder| holder.github_login),
        Some("hubot".to_owned())
    );
    assert_eq!(service.stale_after_ms(), STALE_AFTER_MS);

    Ok(())
}

#[tokio::test]
async fn agent_input_is_validated_before_the_store() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let created = service
        .create_task(project, &octocat(), &request("Add search", true))
        .await?;
    let claim_id = created.claim_id.unwrap_or_default();
    let long_note = "n".repeat(2_001);

    // Act
    let untitled = service
        .create_task(project, &octocat(), &request("", true))
        .await;
    let long_label = service
        .claim_task(project, &octocat(), 1, Some(&"s".repeat(101)), true, None)
        .await;
    let empty_note = service
        .add_note(project, &octocat(), 1, &claim_id, (" ", None))
        .await;
    let empty_summary = service
        .finish_task(
            project,
            &octocat(),
            1,
            &claim_id,
            ("", None, false, None),
            None,
        )
        .await;
    let long_release = service
        .release_task(project, &octocat(), 1, &claim_id, Some(&long_note))
        .await;
    let large_limit = service.changes(project, 0, Some(201)).await;
    let limited = service.changes(project, 0, Some(1)).await?;

    // Assert
    assert!(invalid(untitled, "title must be 1 to 200 characters"));
    assert!(invalid(
        long_label,
        "session must be at most 100 characters"
    ));
    assert!(invalid(empty_note, "note must be 1 to 2000 characters"));
    assert!(invalid(
        empty_summary,
        "summary must be 1 to 2000 characters"
    ));
    assert!(invalid(
        long_release,
        "note must be at most 2000 characters"
    ));
    assert!(invalid(large_limit, "limit must be 1 to 200"));
    assert_eq!(limited.0.len(), 1);

    Ok(())
}

#[tokio::test]
async fn store_failures_reach_the_caller_as_internal() -> Result<(), SyncError> {
    // Arrange
    let service = failing_service(None);

    // Act
    let listed = service.list_projects(OWNER).await;
    let status = service.status(&own(PROJECT_KEY)?).await;
    let authenticated = service
        .authenticate(&format!("ags_{}", "0".repeat(64)))
        .await;

    // Assert
    assert!(matches!(listed, Err(SyncError::Internal(_))));
    assert!(matches!(status, Err(SyncError::Internal(_))));
    assert!(matches!(authenticated, Err(SyncError::Internal(_))));

    Ok(())
}

#[tokio::test]
async fn a_task_answers_its_latest_events_to_agents() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let created = service
        .create_task(project, &octocat(), &request("Add search", true))
        .await?;
    let claim_id = created.claim_id.unwrap_or_default();
    for index in 0..TASK_EVENTS {
        service
            .add_note(
                project,
                &octocat(),
                1,
                &claim_id,
                (&format!("Step {index}"), None),
            )
            .await?;
    }

    // Act
    harness.clock.advance(11);
    let read = service.task(project, 1).await?;
    let all = service.task_detail(&own(PROJECT_KEY)?, 1).await?;

    // Assert
    let detail = read.value.detail;
    assert_eq!(read.read_at_ms, TEST_NOW_MS + 11);
    assert_eq!(detail.events.len(), TASK_EVENTS);
    assert_eq!(all.events.len(), TASK_EVENTS + 2);
    assert_eq!(
        detail.holder.map(|holder| holder.github_login),
        Some("octocat".to_owned())
    );

    Ok(())
}

#[tokio::test]
async fn another_accounts_projects_do_not_exist_for_an_account() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let same_key = CreateProject {
        actor: actor(),
        key: PROJECT_KEY.to_owned(),
        name: "Theirs".to_owned(),
        repositories: Vec::new(),
    };

    // Act
    let listed = service.list_projects(STRANGER).await?;
    let board = service.board(&access(STRANGER, OWNER, PROJECT_KEY)?).await;
    let found = service.project_access(STRANGER, PROJECT_KEY).await;
    let created = service.create_project(STRANGER, &same_key).await;
    let found_after = service.project_access(STRANGER, PROJECT_KEY).await;
    let owners = service.board(&own(PROJECT_KEY)?).await?;
    let still_not_theirs = service.board(&access(STRANGER, OWNER, PROJECT_KEY)?).await;

    // Assert
    assert_eq!(listed.projects, Vec::new());
    assert!(matches!(
        board,
        Err(SyncError::Refused(Refusal::ProjectNotFound))
    ));
    assert!(matches!(
        found,
        Err(SyncError::Refused(Refusal::ProjectNotFound))
    ));
    assert!(
        matches!(created, Err(SyncError::Refused(Refusal::ProjectExists))),
        "the key is taken, whoever holds it"
    );
    assert!(
        matches!(
            found_after,
            Err(SyncError::Refused(Refusal::ProjectNotFound))
        ),
        "a refused creation opens no project"
    );
    assert_eq!(owners.project.name, "Acme");
    assert!(matches!(
        still_not_theirs,
        Err(SyncError::Refused(Refusal::ProjectNotFound))
    ));

    Ok(())
}

#[tokio::test]
async fn starting_work_claims_a_task_once_and_names_the_others_in_progress() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    service
        .create_task(
            &harness.project,
            &hubot(),
            &request("Speed up the recipe view", true),
        )
        .await?;
    harness.clock.advance(1_000);

    // Act
    let started = service
        .start_work(&harness.project, &work("Fix the oven reconnect"))
        .await?;
    let again = service
        .start_work(&harness.project, &work("Fix the oven reconnect"))
        .await;
    let taken_over = service
        .start_work(
            &harness.project,
            &StartWork {
                takeover: Some(2),
                ..work("Fix the oven reconnect")
            },
        )
        .await?;
    let invalid_repository = service
        .start_work(
            &harness.project,
            &StartWork {
                repository: "https://github.com/acme/app".to_owned(),
                ..work("Fix it")
            },
        )
        .await;

    // Assert
    assert!(started.created);
    assert_eq!(started.claim_id, format!("clm_{}", "02".repeat(16)));
    assert_eq!(started.project.key, PROJECT_KEY);
    assert_eq!(started.task.number, 2);
    assert_eq!(started.task.state, TaskState::InProgress);
    assert_eq!(
        started
            .task
            .holder
            .as_ref()
            .and_then(|holder| holder.session.as_deref()),
        Some("studio 3f9c2a")
    );
    let others: Vec<u64> = started.in_progress.iter().map(|task| task.number).collect();
    assert_eq!(others, [1]);
    assert!(matches!(
        &again,
        Err(SyncError::Refused(Refusal::TaskInProgress { project, task, .. }))
            if project == PROJECT_KEY && task.number == 2
    ));
    assert!(!taken_over.created);
    assert_eq!(taken_over.task.number, 2);
    assert_eq!(taken_over.claim_id, format!("clm_{}", "04".repeat(16)));
    assert!(matches!(
        invalid_repository,
        Err(SyncError::Refused(Refusal::Invalid(message))) if message.starts_with("repository")
    ));

    Ok(())
}

async fn seed_explicit_work(harness: &Harness) -> Result<(u64, u64, u64), SyncError> {
    let (service, project) = (&harness.service, &harness.project);
    let milestone = service
        .create_milestone(project, &octocat(), ("Work", "", &[]), &[], (None, None))
        .await?;
    let criteria = vec!["Passes clippy".to_owned(), "Passes coverage".to_owned()];
    let links = vec![ag_sync_types::model::TaskLink {
        label: Some("Spec".to_owned()),
        target: "https://example.com/spec".to_owned(),
    }];
    let req = |title: &str, brief: &str, deps, human_input| TaskRequest {
        acceptance_criteria: criteria.clone(),
        brief: brief.to_owned(),
        depends_on: deps,
        human_input,
        links: links.clone(),
        milestone: milestone.number,
        ..request(title, false)
    };
    let dep = service
        .create_task(
            project,
            &octocat(),
            &req("Prereq", "", vec![], Some(Forecast::none())),
        )
        .await?;
    let forecast = Forecast {
        topic: None,
        kind: Some(Kind::Approval),
        level: Level::Required,
        what: Some("Approve claim".to_owned()),
        when: Some(When::BeforeStart),
    };
    let target = service
        .create_task(
            project,
            &octocat(),
            &req(
                "Claim me",
                "Detailed brief.",
                vec![dep.task.number],
                Some(forecast),
            ),
        )
        .await?;
    let cp_req = TaskRequest {
        acceptance_criteria: Vec::new(),
        kind: TaskKind::Checkpoint,
        links: Vec::new(),
        ..req("Checkpoint", "", vec![], None)
    };
    let cp = service.create_task(project, &octocat(), &cp_req).await?;

    Ok((dep.task.number, target.task.number, cp.task.number))
}

#[tokio::test]
async fn starting_work_by_task_number_returns_full_task_context_and_respects_gates() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let (service, project) = (&harness.service, &harness.project);
    let (dep_number, target_number, cp_number) = seed_explicit_work(&harness).await?;
    let explicit = |task_number| StartWork {
        brief: String::new(),
        task_number: Some(task_number),
        title: String::new(),
        ..work("")
    };

    // Act & Assert
    let gated = service.start_work(project, &explicit(target_number)).await;
    assert!(matches!(
        gated,
        Err(SyncError::Refused(Refusal::HumanInputRequired(_)))
    ));
    let input = RecordHumanInput {
        actor: actor(),
        text: "Approved.".to_owned(),
    };
    service
        .record_human_input_for(project, target_number, &input)
        .await?;
    let started = service
        .start_work(project, &explicit(target_number))
        .await?;
    let on_cp = service.start_work(project, &explicit(cp_number)).await;
    assert!(matches!(
        on_cp,
        Err(SyncError::Refused(Refusal::Invalid(_)))
    ));
    assert!(!started.created);
    assert_eq!(started.task.number, target_number);
    let context = started.task_context.expect("task context");
    assert_eq!(context.brief, "Detailed brief.");
    assert_eq!(
        context.acceptance_criteria,
        ["Passes clippy", "Passes coverage"]
    );
    assert_eq!(
        context
            .links
            .first()
            .map(|link| (link.label.as_deref(), link.target.as_str())),
        Some((Some("Spec"), "https://example.com/spec"))
    );
    assert_eq!(
        context
            .depends_on
            .first()
            .map(|dep_item| (dep_item.number, dep_item.state)),
        Some((dep_number, TaskState::Unclaimed))
    );
    assert_eq!(
        context
            .human_input_recorded
            .as_ref()
            .map(|input_item| input_item.text.as_str()),
        Some("Approved.")
    );

    Ok(())
}

#[tokio::test]
async fn starting_work_no_open_milestone_fits_is_refused_until_one_is_created() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;

    // Act
    let refused = service
        .start_work(&harness.project, &work("Rename the settings page"))
        .await;
    service
        .create_milestone(
            project,
            &octocat(),
            ("Settings", "Rename the settings page.", &[]),
            &[],
            (None, None),
        )
        .await?;
    let started = service
        .start_work(&harness.project, &work("Rename the settings page"))
        .await?;

    // Assert
    assert!(matches!(
        refused,
        Err(SyncError::Refused(Refusal::MilestoneRequired { project })) if project == PROJECT_KEY
    ));
    assert!(started.created);
    assert_eq!(started.milestone.number, 2);

    Ok(())
}

#[tokio::test]
async fn holders_report_activity_finish_and_release_with_their_claim() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let finishing = service
        .start_work(&harness.project, &work("Fix the oven"))
        .await?;
    let releasing = service
        .start_work(&harness.project, &work("Speed up diffs"))
        .await?;
    harness.clock.advance(STALE_AFTER_MS);
    let report = |claim_id: &str| ReportActivity {
        claim_id: claim_id.to_owned(),
    };
    let finish = |claim_id: &str| FinishTask {
        criteria_met: None,
        outcome: None,
        review: None,
        actor: actor(),
        claim_id: claim_id.to_owned(),
        result_url: Some("https://github.com/acme/app/pull/1".to_owned()),
        summary: "Fixed it".to_owned(),
        work_follows_change: false,
    };
    let release = |claim_id: &str| ReleaseClaim {
        actor: actor(),
        claim_id: claim_id.to_owned(),
    };

    // Act
    service
        .report_activity(&own(PROJECT_KEY)?, 1, &report(&finishing.claim_id))
        .await?;
    let reported = service.task_detail(&own(PROJECT_KEY)?, 1).await?;
    let lost = service
        .report_activity(&own(PROJECT_KEY)?, 1, &report("clm_wrong"))
        .await;
    let elsewhere = service
        .report_activity(
            &access(STRANGER, OWNER, PROJECT_KEY)?,
            1,
            &report(&finishing.claim_id),
        )
        .await;
    let finished = service
        .finish_claimed_task(&own(PROJECT_KEY)?, 1, &finish(&finishing.claim_id))
        .await?;
    let finished_again = service
        .finish_claimed_task(&own(PROJECT_KEY)?, 1, &finish(&finishing.claim_id))
        .await;
    let released = service
        .release_claim(&own(PROJECT_KEY)?, 2, &release(&releasing.claim_id))
        .await?;
    let released_again = service
        .release_claim(&own(PROJECT_KEY)?, 2, &release(&releasing.claim_id))
        .await;

    // Assert
    assert_eq!(reported.task.state, TaskState::InProgress);
    assert_eq!(
        reported.holder.map(|holder| holder.last_activity_at_ms),
        Some(reported.task.created_at_ms + STALE_AFTER_MS)
    );
    assert_eq!(reported.events.len(), 2);
    assert!(matches!(
        lost,
        Err(SyncError::Refused(Refusal::NotYourClaim { number: 1, .. }))
    ));
    assert!(matches!(
        elsewhere,
        Err(SyncError::Refused(Refusal::ProjectNotFound))
    ));
    assert_eq!(finished.task.state, TaskState::Done);
    assert_eq!(finished.task.summary.as_deref(), Some("Fixed it"));
    assert_eq!(finished.holder, None);
    assert_eq!(
        finished
            .events
            .last()
            .map(|event| (event.kind, event.actor.as_str())),
        Some((EventKind::TaskFinished, "admin"))
    );
    assert!(matches!(
        finished_again,
        Err(SyncError::Refused(Refusal::TaskClosed { number: 1, .. }))
    ));
    assert_eq!(released.task.state, TaskState::Unclaimed);
    assert_eq!(
        released.events.last().map(|event| event.kind),
        Some(EventKind::ClaimReleased)
    );
    assert!(matches!(
        released_again,
        Err(SyncError::Refused(Refusal::NotYourClaim { number: 2, .. }))
    ));

    Ok(())
}

#[tokio::test]
async fn the_holders_use_cases_need_an_actor_and_a_project() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let held = service
        .start_work(&harness.project, &work("Fix the oven"))
        .await?;
    let anonymous = Actor {
        github_id: 1,
        github_login: String::new(),
    };
    let finish = FinishTask {
        criteria_met: None,
        outcome: None,
        review: None,
        actor: anonymous.clone(),
        claim_id: held.claim_id.clone(),
        result_url: None,
        summary: "Fixed it".to_owned(),
        work_follows_change: false,
    };
    let release = ReleaseClaim {
        actor: anonymous,
        claim_id: held.claim_id,
    };

    // Act
    let nameless_finish = service
        .finish_claimed_task(&own(PROJECT_KEY)?, 1, &finish)
        .await;
    let nameless_release = service.release_claim(&own(PROJECT_KEY)?, 1, &release).await;
    let named = FinishTask {
        actor: actor(),
        ..finish.clone()
    };
    let unknown = service
        .finish_claimed_task(&own("missing")?, 1, &named)
        .await;

    // Assert
    for refused in [nameless_finish, nameless_release] {
        assert!(invalid(
            refused,
            "actor.github_login must be 1 to 100 characters"
        ));
    }
    assert!(matches!(
        unknown,
        Err(SyncError::Refused(Refusal::ProjectNotFound))
    ));

    Ok(())
}

#[tokio::test]
async fn context_and_milestone_reads_keep_their_bounds() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    for number in 1..=CONTEXT_MILESTONES + 1 {
        service
            .create_milestone(
                project,
                &octocat(),
                (&format!("Goal {number}"), "", &[]),
                &[],
                (None, None),
            )
            .await?;
    }
    service
        .close_milestone(project, &octocat(), 1, MilestoneStatus::Canceled, None)
        .await?;
    let mut canceled = Vec::new();
    for number in 1..=MILESTONE_GROUP_ROWS + 3 {
        let created = service
            .create_task(
                project,
                &octocat(),
                &TaskRequest {
                    acceptance_criteria: vec!["It works".to_owned()],
                    milestone: 2,
                    not_duplicates: {
                        let number = u64::try_from(number).unwrap_or_default();
                        (number.saturating_sub(10).max(1)..number).collect()
                    },
                    ..request(&format!("Task {number}"), false)
                },
            )
            .await?;
        canceled.extend((number <= 2).then_some(created.task.number));
    }
    for number in canceled {
        harness.clock.advance(1);
        service
            .cancel_task(&own(PROJECT_KEY)?, number, &cancel())
            .await?;
    }

    // Act
    let context = service.context(project, "octocat").await?;
    let read = service.read_milestone(project, 2).await?;

    // Assert
    assert_eq!(read.read_at_ms, TEST_NOW_MS + 2);
    assert_eq!(context.read_at_ms, TEST_NOW_MS + 2);
    let numbers: Vec<u64> = context
        .board
        .milestones
        .iter()
        .map(|summary| summary.milestone.number)
        .collect();
    assert_eq!(numbers.len(), CONTEXT_MILESTONES);
    assert_eq!(numbers.first(), Some(&2), "a closed milestone is left out");
    assert_eq!(context.more_milestones, 1);
    assert_eq!(read.open.len(), MILESTONE_GROUP_ROWS);
    assert_eq!(read.more_open, 1);
    let closed: Vec<u64> = read.closed.iter().map(|task| task.number).collect();
    assert_eq!(closed, [2, 1], "the most recently changed first");
    assert_eq!(read.more_closed, 0);
    assert_eq!(read.detail.tasks, Vec::new());
    assert_eq!(read.detail.counts.canceled, 2);
    assert_eq!(read.detail.events.len(), TASK_EVENTS);

    Ok(())
}

/// Returns the task of a `create_tasks` call titled `title`, depending on
/// the earlier tasks of the call at `depends_on_new`.
fn planned(title: &str, depends_on_new: &[u64]) -> PlannedRequest {
    PlannedRequest {
        depends_on_new: depends_on_new.to_vec(),
        request: request(title, false),
    }
}

#[tokio::test]
async fn a_plan_is_filed_in_one_call_of_one_to_twenty_five_tasks() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_task(project, &octocat(), &request("Load the record", false))
        .await?;
    let titles: Vec<String> = (1..=26)
        .map(|index| format!("Step {index} of the plan"))
        .collect();
    let call = |count: usize| -> Vec<PlannedRequest> {
        titles
            .iter()
            .take(count)
            .map(|title| planned(title, &[]))
            .collect()
    };
    let mut plan = vec![
        PlannedRequest {
            request: TaskRequest {
                acceptance_criteria: vec!["It works".to_owned()],
                depends_on: vec![1],
                ..request("Draw the garden map", false)
            },
            ..planned("Draw the garden map", &[])
        },
        planned("Rank the ready tasks", &[1]),
        planned("Count open bugs", &[]),
    ];
    plan[2].request.title = "Count open bugs".to_owned();

    // Act
    let none = service.create_tasks(project, &octocat(), &[]).await;
    let too_many = service.create_tasks(project, &octocat(), &call(26)).await;
    let created = service.create_tasks(project, &octocat(), &plan).await?;
    let full = service.create_tasks(project, &octocat(), &call(25)).await?;

    // Assert
    let message = "tasks must name 1 to 25 tasks; file a larger plan in its order across calls";
    for refused in [none, too_many] {
        assert!(
            matches!(&refused, Err(SyncError::Refused(Refusal::Invalid(text))) if text == message),
            "{refused:?}"
        );
    }
    let answered: Vec<(u64, Vec<(u64, TaskState)>)> = created
        .iter()
        .map(|created| {
            (
                created.task.number,
                created
                    .dependencies
                    .iter()
                    .map(|dependency| (dependency.number, dependency.state))
                    .collect(),
            )
        })
        .collect();
    assert_eq!(
        answered,
        [
            (2, vec![(1, TaskState::Unclaimed)]),
            (3, vec![(2, TaskState::Unclaimed)]),
            (4, vec![]),
        ]
    );
    assert!(created.iter().all(|created| created.claim_id.is_none()));
    assert_eq!(full.len(), 25);
    assert_eq!(full.last().map(|created| created.task.number), Some(29));

    Ok(())
}

#[tokio::test]
async fn a_call_names_the_position_of_the_task_it_refuses() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let with = |title: &str, change: fn(&mut TaskRequest)| -> Vec<PlannedRequest> {
        let mut second = planned(title, &[]);
        change(&mut second.request);
        vec![planned("Draw the garden map", &[]), second]
    };

    // Act
    let refusals = [
        service
            .create_tasks(project, &octocat(), &with("", |_| {}))
            .await,
        service
            .create_tasks(
                project,
                &octocat(),
                &with("Find the bug", |request| {
                    request.found_in = Some(ag_sync_types::model::TaskLink {
                        label: None,
                        target: "https://ci.example/1".to_owned(),
                    });
                }),
            )
            .await,
        service
            .create_tasks(
                project,
                &octocat(),
                &with("Link it", |request| {
                    request.links = vec![ag_sync_types::model::TaskLink {
                        label: None,
                        target: String::new(),
                    }];
                }),
            )
            .await,
        service
            .create_tasks(project, &octocat(), &with("draw THE garden map", |_| {}))
            .await,
        service
            .create_tasks(
                project,
                &octocat(),
                &with("Label it", |request| {
                    request.session = Some("x".repeat(101));
                }),
            )
            .await,
    ];

    // Assert
    let messages: Vec<String> = refusals
        .into_iter()
        .map(|refused| match refused {
            Err(SyncError::Refused(Refusal::Invalid(message))) => message,
            other => format!("{other:?}"),
        })
        .collect();
    assert!(messages[0].starts_with("@2: title "), "{}", messages[0]);
    assert!(messages[1].starts_with("@2: found_in "), "{}", messages[1]);
    assert!(messages[2].starts_with("@2: "), "{}", messages[2]);
    assert_eq!(
        messages[3],
        "tasks @1 and @2 have the same title; give each task of a call its own title"
    );
    assert!(messages[4].starts_with("session "), "{}", messages[4]);
    let (events, latest_seq) = service.changes(project, 0, None).await?;
    assert_eq!((events.len(), latest_seq), (1, 1));

    Ok(())
}

#[tokio::test]
async fn a_checkpoints_finish_answers_what_it_produced_and_the_context_lists_checkpoints()
-> TestResult {
    // Arrange: #1 to #10 are a chain; #11 is a held checkpoint #12 depends
    // on; #13 follows #11 up after #10, so the finish makes #12 eleven deep.
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let steps = [
        "Load", "Parse", "Index", "Rank", "Store", "Render", "Cache", "Verify", "Package", "Sign",
    ];
    for (number, step) in (1_u64..).zip(steps) {
        let request = TaskRequest {
            acceptance_criteria: vec!["It works".to_owned()],
            depends_on: (number > 1).then(|| number - 1).into_iter().collect(),
            ..request(step, false)
        };
        service.create_task(project, &octocat(), &request).await?;
    }
    let held = service
        .create_task(
            project,
            &octocat(),
            &TaskRequest {
                acceptance_criteria: vec!["It works".to_owned()],
                kind: TaskKind::Checkpoint,
                ..request("Plan the release", true)
            },
        )
        .await?;
    service
        .create_task(
            project,
            &octocat(),
            &TaskRequest {
                acceptance_criteria: vec!["It works".to_owned()],
                depends_on: vec![11],
                ..request("Ship the release", false)
            },
        )
        .await?;
    service
        .create_task(
            project,
            &octocat(),
            &TaskRequest {
                acceptance_criteria: vec!["It works".to_owned()],
                depends_on: vec![10],
                follows_up: Some(11),
                not_duplicates: vec![11, 12],
                ..request("Tag the release", false)
            },
        )
        .await?;
    service
        .create_task(
            project,
            &octocat(),
            &TaskRequest {
                acceptance_criteria: vec!["It works".to_owned()],
                kind: TaskKind::Checkpoint,
                ..request("Plan the launch", false)
            },
        )
        .await?;

    // Act
    let finished = service
        .finish_task(
            project,
            &octocat(),
            11,
            &held.claim_id.unwrap_or_default(),
            ("Planned", None, false, None),
            None,
        )
        .await?;
    let context = service.context(project, "octocat").await?;

    // Assert
    let numbers =
        |tasks: &[TaskSummary]| -> Vec<u64> { tasks.iter().map(|task| task.number).collect() };
    assert_eq!(numbers(&finished.produced), [13]);
    assert_eq!(numbers(&finished.dependents), [12]);
    assert_eq!(finished.dependents[0].waits_on, Some(vec![13]));
    assert_eq!(numbers(&context.ready_to_plan), [14]);
    assert_eq!(numbers(&context.past_horizon), [12]);
    assert_eq!(numbers(&context.board.unclaimed), [1]);
    assert_eq!(
        (context.more_ready_to_plan, context.more_past_horizon),
        (0, 0)
    );

    Ok(())
}

/// Returns a harness whose M1 (pos 2) holds #2, M2 (pos 3) holds #1, and
/// M3 (pos 1) holds #3 and depends on M1, lifting M1 above M2.
async fn milestones_in_order() -> Result<Harness, SyncError> {
    let harness = Harness::new().await?;
    let (service, project) = (&harness.service, &harness.project);
    service
        .create_milestone(project, &octocat(), ("Docs", "", &[]), &[], (None, None))
        .await?;
    service
        .create_milestone(
            project,
            &octocat(),
            ("Release", "", &[]),
            &[1],
            (Some(1), None),
        )
        .await?;
    for (title, milestone) in [("Write docs", 2), ("Fix oven", 1), ("Ship", 3)] {
        service
            .create_task(
                project,
                &octocat(),
                &TaskRequest {
                    acceptance_criteria: vec!["It works".to_owned()],
                    milestone,
                    ..request(title, false)
                },
            )
            .await?;
    }

    Ok(harness)
}

/// Returns the numbers of `tasks`, in order.
fn task_numbers(tasks: &[TaskSummary]) -> Vec<u64> {
    tasks.iter().map(|task| task.number).collect()
}

#[tokio::test]
async fn a_milestone_holds_back_the_tasks_of_those_that_depend_on_it_while_it_is_open() -> TestResult
{
    // Arrange
    let harness = milestones_in_order().await?;
    let (service, project) = (&harness.service, &harness.project);

    // Act
    let context = service.context(project, "octocat").await?;
    let read = service.read_milestone(project, 3).await?;

    // Assert
    assert_eq!(
        task_numbers(&context.board.unclaimed),
        [2, 1],
        "M1 works at M3's effective position"
    );
    assert_eq!(task_numbers(&context.waiting), [3]);
    assert_eq!(context.waiting[0].waits_on_milestones, Some(vec![1]));
    assert_eq!(
        context.board.unclaimed[0].waits_on_milestones,
        Some(Vec::new())
    );
    let order: Vec<u64> = context
        .board
        .milestones
        .iter()
        .map(|summary| summary.milestone.number)
        .collect();
    assert_eq!(order, [1, 3, 2], "M3 right after M1, then the P2 M2");
    assert_eq!(
        context.milestone_statuses,
        [
            (1, MilestoneStatus::Open),
            (2, MilestoneStatus::Open),
            (3, MilestoneStatus::Open),
        ]
        .into_iter()
        .collect()
    );
    assert_eq!(context.needed_by, [(1, vec![3])].into_iter().collect());
    let dependencies: Vec<u64> = read
        .detail
        .dependencies
        .iter()
        .map(|milestone| milestone.number)
        .collect();
    assert_eq!(dependencies, [1]);
    assert_eq!(read.open[0].waits_on_milestones, Some(vec![1]));

    Ok(())
}

#[tokio::test]
async fn a_milestones_dependencies_change_and_a_done_one_holds_nothing_back() -> TestResult {
    // Arrange
    let harness = milestones_in_order().await?;
    let (service, project) = (&harness.service, &harness.project);
    let add = |numbers: Vec<u64>| DependencyChange {
        add: numbers,
        remove: Vec::new(),
    };

    // Act
    let empty = service
        .edit_milestone_dependencies(project, &octocat(), 2, (DependencyChange::default(), None))
        .await;
    let cycle = service
        .edit_milestone_dependencies(project, &octocat(), 1, (add(vec![3]), None))
        .await;
    let edited = service
        .edit_milestone_dependencies(project, &octocat(), 2, (add(vec![3]), Some("planner")))
        .await?;
    service
        .close_milestone(project, &octocat(), 1, MilestoneStatus::Done, None)
        .await?;
    let after = service.context(project, "octocat").await?;
    let board = service.board(&own(PROJECT_KEY)?).await?;

    // Assert
    assert!(matches!(
        empty,
        Err(SyncError::Refused(Refusal::Invalid(message)))
            if message == "add or remove must name at least one milestone"
    ));
    assert!(matches!(
        cycle,
        Err(SyncError::Refused(Refusal::DependencyCycle(message)))
            if message == "M1 cannot depend on M3: M3 already depends on M1"
    ));
    let edited_dependencies: Vec<u64> = edited
        .dependencies
        .iter()
        .map(|milestone| milestone.number)
        .collect();
    assert_eq!(edited_dependencies, [3]);
    assert!(edited.tasks.is_empty() && edited.events.is_empty());
    assert_eq!(task_numbers(&after.waiting), [1], "#1 now waits on M3");
    assert_eq!(
        task_numbers(&after.board.unclaimed),
        [3, 2],
        "M1 is done, and its open task stays"
    );
    let waits = |number: u64| {
        board
            .unclaimed
            .iter()
            .find(|task| task.number == number)
            .and_then(|task| task.waits_on_milestones.clone())
    };
    assert_eq!(waits(3), Some(Vec::new()));
    assert_eq!(waits(1), Some(vec![3]));

    Ok(())
}

#[tokio::test]
async fn a_finished_task_names_no_dependent_ready_that_waits_on_a_milestone() -> TestResult {
    // Arrange: #4 under M3 depends on #2 under M1, which M3 depends on, and
    // #5 under M1 depends on #2 too.
    let harness = milestones_in_order().await?;
    let (service, project) = (&harness.service, &harness.project);
    for (title, milestone) in [("Ship oven", 3), ("Tune oven", 1)] {
        service
            .create_task(
                project,
                &octocat(),
                &TaskRequest {
                    acceptance_criteria: vec!["It works".to_owned()],
                    depends_on: vec![2],
                    milestone,
                    ..request(title, false)
                },
            )
            .await?;
    }
    let claim = service
        .claim_task(project, &octocat(), 2, Some("api"), false, None)
        .await?;

    // Act
    let before = service.task(project, 2).await?.value.detail;
    let shipping = service.task(project, 4).await?.value.detail;
    let tuning = service.task(project, 5).await?.value.detail;
    let finished = service
        .finish_task(
            project,
            &octocat(),
            2,
            &claim.claim_id,
            ("Fixed.", None, false, None),
            None,
        )
        .await?;
    let after = service.task(project, 2).await?.value.detail;

    // Assert
    let waits: Vec<(u64, Option<Vec<u64>>)> = before
        .dependents
        .unwrap_or_default()
        .into_iter()
        .map(|task| (task.number, task.waits_on_milestones))
        .collect();
    assert_eq!(waits, [(4, Some(vec![1])), (5, Some(Vec::new()))]);
    assert_eq!(shipping.task.waits_on_milestones, Some(vec![1]));
    assert_eq!(tuning.task.waits_on_milestones, Some(Vec::new()));
    assert_eq!(task_numbers(&finished.ready), [5], "#4 still waits on M1");
    assert_eq!(
        after.task.waits_on_milestones, None,
        "a done task waits on nothing"
    );

    Ok(())
}

#[tokio::test]
async fn a_closed_milestones_open_task_is_ready_by_the_milestones_own_position() -> TestResult {
    // Arrange: #1 under M1 at position 2, and #2 under M2 at position 1, which
    // is done.
    let harness = Harness::new().await?;
    let (service, project) = (&harness.service, &harness.project);
    service
        .create_milestone(project, &octocat(), ("Docs", "", &[]), &[], (Some(1), None))
        .await?;
    for (title, milestone) in [("Fix oven", 1), ("Write docs", 2)] {
        service
            .create_task(
                project,
                &octocat(),
                &TaskRequest {
                    acceptance_criteria: vec!["It works".to_owned()],
                    milestone,
                    ..request(title, false)
                },
            )
            .await?;
    }
    service
        .close_milestone(project, &octocat(), 2, MilestoneStatus::Done, None)
        .await?;

    // Act
    let context = service.context(project, "octocat").await?;

    // Assert
    assert_eq!(task_numbers(&context.board.unclaimed), [2, 1]);

    Ok(())
}

/// Returns whether `harness`'s embedder was woken since the last call, and
/// takes the wake.
fn woken(harness: &Harness) -> bool {
    harness.wake.notified().now_or_never().is_some()
}

#[tokio::test]
async fn every_write_that_may_change_a_tasks_text_wakes_the_embedder() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    woken(&harness);

    // Act
    let held = service
        .create_task(project, &octocat(), &request("Held", true))
        .await?;
    let created = woken(&harness);
    service
        .create_tasks(
            project,
            &octocat(),
            &[PlannedRequest {
                depends_on_new: Vec::new(),
                request: request("Planned", false),
            }],
        )
        .await?;
    let planned = woken(&harness);
    service
        .create_task_as_administrator(project, &admin_task("Administered"))
        .await?;
    let administered = woken(&harness);
    service
        .edit_task(
            project,
            &octocat(),
            2,
            (Some("Planned again"), None, None),
            (None, None),
            None,
        )
        .await?;
    let edited = woken(&harness);
    service
        .cancel_open_task(project, &octocat(), 3, ("Not needed", None))
        .await?;
    let canceled = woken(&harness);
    service
        .finish_task(
            project,
            &octocat(),
            held.task.number,
            held.claim_id.as_deref().unwrap_or_default(),
            ("Done", None, false, None),
            None,
        )
        .await?;
    let finished = woken(&harness);
    service
        .start_work(project, &work("Fix the oven reconnect"))
        .await?;
    let started = woken(&harness);
    service.task_detail(project, 1).await?;
    let read = woken(&harness);

    // Assert
    assert!(created && planned && administered && edited);
    assert!(canceled && finished && started);
    assert!(!read);

    Ok(())
}

#[tokio::test]
async fn a_forecast_is_filed_edited_and_answered_and_refused_naming_human_input() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let forecast = |level, what: &str| Forecast {
        topic: None,
        kind: Some(Kind::Decision),
        level,
        what: Some(what.to_owned()),
        when: Some(When::BeforeStart),
    };
    let filed = CreateTask {
        human_input: Some(forecast(Level::Likely, "pick the model")),
        ..admin_task("Forecast")
    };
    let refused_file = CreateTask {
        human_input: Some(Forecast {
            kind: None,
            ..forecast(Level::Likely, "pick the model")
        }),
        ..admin_task("Refused")
    };

    // Act
    let created = service
        .create_task_as_administrator(project, &filed)
        .await?;
    let refused_task = service
        .create_task_as_administrator(project, &refused_file)
        .await;
    let edited = service
        .edit_task(
            project,
            &octocat(),
            1,
            (None, None, None),
            (Some(forecast(Level::Required, "pick the model")), None),
            Some("planning"),
        )
        .await?;
    let refused_edit = service
        .edit_task(
            project,
            &octocat(),
            1,
            (None, None, None),
            (Some(forecast(Level::Required, " ")), None),
            None,
        )
        .await;
    let answered = service
        .record_human_input_for(
            project,
            1,
            &RecordHumanInput {
                actor: actor(),
                text: "Use Opus".to_owned(),
            },
        )
        .await?;

    // Assert
    let level = |detail: &TaskDetail| detail.task.human_input.as_ref().map(|input| input.level);
    assert_eq!(level(&created), Some(Level::Likely));
    assert_eq!(level(&edited.detail), Some(Level::Required));
    assert_eq!(
        edited
            .detail
            .events
            .last()
            .map(|event| (event.kind, event.session.as_deref())),
        Some((EventKind::TaskHumanInputSet, Some("planning")))
    );
    assert_eq!(
        answered
            .task
            .human_input_recorded
            .map(|recorded| recorded.text),
        Some("Use Opus".to_owned())
    );
    for refused in [refused_task.err(), refused_edit.err()] {
        assert!(
            matches!(
                &refused,
                Some(SyncError::Refused(Refusal::Invalid(message)))
                    if message.starts_with("human_input")
            ),
            "{refused:?}"
        );
    }

    Ok(())
}

#[tokio::test]
async fn acceptance_criteria_are_set_edited_and_refused_naming_acceptance_criteria() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let list = |values: &[&str]| -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    };
    let with = CreateTask {
        acceptance_criteria: list(&["  Tests pass ", "Docs match"]),
        ..admin_task("Criteria")
    };
    let repeated = CreateTask {
        acceptance_criteria: list(&["Docs", "Docs"]),
        ..admin_task("Repeated")
    };

    // Act
    let created = service.create_task_as_administrator(project, &with).await?;
    let refused_task = service
        .create_task_as_administrator(project, &repeated)
        .await;
    let milestone = service
        .create_milestone(
            project,
            &octocat(),
            ("Oven", "", &list(&["One"])),
            &[],
            (None, None),
        )
        .await?;
    let refused_milestone = service
        .create_milestone(
            project,
            &octocat(),
            ("Again", "", &list(&["One", "One"])),
            &[],
            (None, None),
        )
        .await;
    let edited = service
        .edit_task(
            project,
            &octocat(),
            1,
            (None, None, Some(&list(&["Three"]))),
            (None, None),
            None,
        )
        .await?;
    let refused_edit = service
        .edit_task(
            project,
            &octocat(),
            1,
            (None, None, Some(&list(&[""]))),
            (None, None),
            None,
        )
        .await;
    let edited_milestone = service
        .edit_milestone(
            project,
            &octocat(),
            2,
            (None, None, Some(&list(&["Two", "Three"]))),
        )
        .await?;

    // Assert
    assert_eq!(
        created.task.acceptance_criteria,
        ["Tests pass", "Docs match"]
    );
    assert_eq!(milestone.acceptance_criteria, ["One"]);
    assert_eq!(edited.detail.task.acceptance_criteria, ["Three"]);
    assert_eq!(edited_milestone.acceptance_criteria, ["Two", "Three"]);
    for refused in [
        refused_task.err(),
        refused_milestone.err(),
        refused_edit.err(),
    ] {
        assert!(
            matches!(
                &refused,
                Some(SyncError::Refused(Refusal::Invalid(message)))
                    if message.starts_with("acceptance_criteria")
            ),
            "{refused:?}"
        );
    }

    Ok(())
}

/// Files the tasks of the owner queue's order: #3 under the first-placed
/// milestone, #4 holding up two tasks, #1 one, and the rest none.
async fn file_queue_tasks(harness: &Harness) -> TestResult {
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_milestone(
            project,
            &octocat(),
            ("First", "", &[]),
            &[],
            (Some(1), None),
        )
        .await?;
    let forecast = |level, when| {
        Some(Forecast {
            topic: None,
            kind: Some(Kind::Decision),
            level,
            what: Some("pick the model".to_owned()),
            when: Some(when),
        })
    };
    for (filed, (title, milestone, depends_on, human_input)) in [
        ("Likely", 1, vec![], forecast(Level::Likely, When::MidWork)),
        (
            "Required before start",
            1,
            vec![],
            forecast(Level::Required, When::BeforeStart),
        ),
        (
            "Urgent",
            2,
            vec![],
            forecast(Level::Likely, When::AtLanding),
        ),
        (
            "Certain",
            1,
            vec![],
            forecast(Level::Certain, When::MidWork),
        ),
        ("Waits on 1", 1, vec![1], Some(Forecast::none())),
        ("Waits on 4", 1, vec![4], Some(Forecast::none())),
        ("Also waits on 4", 1, vec![4], Some(Forecast::none())),
        (
            "Required at landing",
            1,
            vec![],
            forecast(Level::Required, When::AtLanding),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let filed = u64::try_from(filed).unwrap_or_default();
        service
            .create_task(
                project,
                &octocat(),
                &TaskRequest {
                    acceptance_criteria: vec!["It works".to_owned()],
                    depends_on,
                    human_input,
                    milestone,
                    not_duplicates: (1..=filed).collect(),
                    ..request(title, false)
                },
            )
            .await?;
    }

    Ok(())
}

#[tokio::test]
async fn the_owner_queue_orders_by_gate_position_what_each_holds_up_level_when_and_number()
-> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    harness.every_question_waits().await?;
    file_queue_tasks(&harness).await?;
    let service = &harness.service;
    let project = &harness.project;

    // Act
    let context = service.context(project, "octocat").await?;
    let board = service.board(project).await?;

    // Assert
    let queue: Vec<(u64, Option<u64>)> = board
        .owner_queue
        .iter()
        .map(|row| (row.task.number, row.holds_up))
        .collect();
    assert_eq!(
        queue,
        [
            (2, Some(0)),
            (3, Some(0)),
            (4, Some(2)),
            (1, Some(1)),
            (8, Some(0))
        ],
        "the question that stops work, then the urgent milestone's task, then what each holds up, \
         then level and when"
    );
    assert_eq!(board.owner_queue_more, 0);
    assert_eq!(context.board.owner_queue, board.owner_queue);
    assert_eq!(context.board.owner_queue_more, 0);
    let forecast = board.owner_queue[0].task.human_input.as_ref();
    assert_eq!(forecast.map(|input| input.level), Some(Level::Required));

    Ok(())
}

/// A task of a runway test: its title, what it depends on, and its forecast.
type Filed<'a> = (&'a str, Vec<u64>, Option<(Level, When)>);

/// Files tasks into milestone 1, each as `(title, depends_on, forecast)`,
/// numbered in order, and returns nothing: the runway tests read them.
async fn file_runway_tasks(harness: &Harness, tasks: &[Filed<'_>]) -> TestResult {
    for (filed, (title, depends_on, forecast)) in tasks.iter().enumerate() {
        let filed = u64::try_from(filed).unwrap_or_default();
        harness
            .service
            .create_task(
                &harness.project,
                &octocat(),
                &TaskRequest {
                    acceptance_criteria: vec!["It works".to_owned()],
                    depends_on: depends_on.clone(),
                    human_input: Some(forecast.map_or_else(Forecast::none, |(level, when)| {
                        Forecast {
                            topic: None,
                            kind: Some(Kind::Decision),
                            level,
                            what: Some("pick the model".to_owned()),
                            when: Some(when),
                        }
                    })),
                    not_duplicates: (1..=filed).collect(),
                    ..request(title, false)
                },
            )
            .await?;
    }

    Ok(())
}

#[tokio::test]
async fn the_runway_is_the_whole_open_work_when_no_question_stops_any() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    file_runway_tasks(
        &harness,
        &[
            ("Plain", vec![], None),
            ("After plain", vec![1], None),
            (
                "Asks mid-work",
                vec![],
                Some((Level::Certain, When::MidWork)),
            ),
            (
                "Asks at landing",
                vec![],
                Some((Level::Required, When::AtLanding)),
            ),
        ],
    )
    .await?;

    // Act
    let context = harness.service.context(&harness.project, "octocat").await?;

    // Assert
    assert_eq!(context.runway.gates, []);
    assert_eq!(context.runway.remaining, 4);
    assert_eq!(context.runway_what, None);

    Ok(())
}

#[tokio::test]
async fn the_runway_counts_what_one_unanswered_question_leaves_to_start() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    file_runway_tasks(
        &harness,
        &[
            (
                "Asks first",
                vec![],
                Some((Level::Required, When::BeforeStart)),
            ),
            ("After the answer", vec![1], None),
            ("After that", vec![2], None),
            ("Free", vec![], None),
            ("Free too", vec![], None),
        ],
    )
    .await?;

    // Act
    let context = harness.service.context(&harness.project, "octocat").await?;
    let board = harness.service.board(&harness.project).await?;

    // Assert
    let gate = context.runway.gates.first();
    assert_eq!(
        gate.map(|gate| (gate.question, gate.blocks, gate.runway)),
        Some((1, 3, 2))
    );
    assert_eq!(context.runway.gates.len(), 1);
    assert_eq!(context.runway.remaining, 2);
    assert_eq!(
        context.runway_what.as_deref(),
        Some("required decision before start: pick the model")
    );
    assert_eq!(
        board.owner_queue.first().map(|row| row.task.number),
        Some(1)
    );

    Ok(())
}

#[tokio::test]
async fn several_unanswered_questions_order_by_which_stops_work_soonest() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    harness.every_question_waits().await?;
    harness
        .service
        .create_milestone(
            &harness.project,
            &octocat(),
            ("First", "", &[]),
            &[],
            (Some(1), None),
        )
        .await?;
    file_runway_tasks(
        &harness,
        &[
            (
                "Certain, soonest by milestone",
                vec![],
                Some((Level::Certain, When::MidWork)),
            ),
            (
                "Required, later",
                vec![],
                Some((Level::Required, When::BeforeStart)),
            ),
            ("After the later one", vec![2], None),
            ("Also after it", vec![2], None),
            ("Free", vec![], None),
        ],
    )
    .await?;
    harness
        .service
        .create_task(
            &harness.project,
            &octocat(),
            &TaskRequest {
                acceptance_criteria: vec!["It works".to_owned()],
                human_input: Some(Forecast {
                    topic: None,
                    kind: Some(Kind::Decision),
                    level: Level::Required,
                    what: Some("pick the model".to_owned()),
                    when: Some(When::BeforeStart),
                }),
                milestone: 2,
                not_duplicates: (1..=5).collect(),
                ..request("Required, in the first milestone", false)
            },
        )
        .await?;

    // Act
    let context = harness.service.context(&harness.project, "octocat").await?;
    let board = harness.service.board(&harness.project).await?;

    // Assert
    let gates: Vec<(u64, u64, u64)> = context
        .runway
        .gates
        .iter()
        .map(|gate| (gate.question, gate.blocks, gate.runway))
        .collect();
    assert_eq!(gates, [(6, 1, 5), (2, 3, 3)]);
    assert_eq!(context.runway.remaining, 2);
    let queue: Vec<u64> = board
        .owner_queue
        .iter()
        .map(|row| row.task.number)
        .collect();
    assert_eq!(
        queue,
        [6, 2, 1],
        "the gates by what they stop soonest, then the question that stops nothing"
    );

    Ok(())
}

#[tokio::test]
async fn the_owner_queue_orders_by_position_level_and_number_past_the_roadmaps_limit() -> TestResult
{
    // Arrange
    let harness = Harness::new().await?;
    harness.every_question_waits().await?;
    file_queue_tasks(&harness).await?;
    let service = &harness.service;
    let project = &harness.project;

    // Act
    let context = service
        .context_within(
            project,
            "octocat",
            RoadmapLimits {
                open_tasks: 3,
                ..RoadmapLimits::ANSWER
            },
        )
        .await?;

    // Assert
    let queue: Vec<(u64, Option<u64>)> = context
        .board
        .owner_queue
        .iter()
        .map(|row| (row.task.number, row.holds_up))
        .collect();
    assert_eq!(
        queue,
        [(2, None), (3, None), (8, None), (4, None), (1, None)],
        "no dependency was read, so no row says what it holds up"
    );

    Ok(())
}

#[tokio::test]
async fn the_owner_queue_leaves_out_an_answered_task_a_closed_one_and_the_gate_the_forecast_states()
-> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    harness.every_question_waits().await?;
    file_queue_tasks(&harness).await?;
    let service = &harness.service;
    let project = &harness.project;
    let before = service.board(project).await?;

    // Act
    service
        .record_human_input_for(
            project,
            4,
            &RecordHumanInput {
                actor: actor(),
                text: "Use Opus".to_owned(),
            },
        )
        .await?;
    service
        .cancel_task(&own(PROJECT_KEY)?, 8, &cancel())
        .await?;
    let after = service.board(project).await?;
    let listed = service.list_projects(OWNER).await?;

    // Assert
    let gated = before.owner_queue.iter().find(|row| row.task.number == 2);
    assert_eq!(
        gated.map(|row| row.task.blocked.is_none()),
        Some(true),
        "the forecast says what the derived gate would"
    );
    let numbers: Vec<u64> = after
        .owner_queue
        .iter()
        .map(|row| row.task.number)
        .collect();
    assert_eq!(numbers, [2, 3, 1]);
    assert_eq!(
        listed.projects[0].owner_queue_count,
        Some(3),
        "the list counts what the board lists"
    );
    assert_eq!(
        before.owner_queue.len(),
        5,
        "the answer and the cancellation came after"
    );

    Ok(())
}

#[tokio::test]
async fn the_owner_queue_lists_fifty_tasks_and_counts_the_rest() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    harness.every_question_waits().await?;
    let service = &harness.service;
    let project = &harness.project;
    let asking = Forecast {
        topic: None,
        kind: Some(Kind::Approval),
        level: Level::Certain,
        what: Some("approve it".to_owned()),
        when: Some(When::AtLanding),
    };
    for index in 0..OWNER_QUEUE_TASKS + 2 {
        service
            .create_task(
                project,
                &octocat(),
                &TaskRequest {
                    human_input: Some(asking.clone()),
                    not_duplicates: {
                        let number = u64::try_from(index).unwrap_or_default();
                        (number.saturating_sub(10).max(1)..=number).collect()
                    },
                    ..request(&format!("Ask {index}"), false)
                },
            )
            .await?;
    }

    // Act
    let board = service.board(project).await?;

    // Assert
    assert_eq!(board.owner_queue.len(), OWNER_QUEUE_TASKS);
    assert_eq!(board.owner_queue_more, 2);
    assert_eq!(
        board.owner_queue.first().map(|row| row.task.number),
        Some(1)
    );

    Ok(())
}

#[tokio::test]
async fn the_contexts_owner_queue_lists_the_askers_tasks_before_the_cap_cuts_others() -> TestResult
{
    // Arrange
    let harness = Harness::new().await?;
    harness.every_question_waits().await?;
    let service = &harness.service;
    let project = &harness.project;
    let asking = Forecast {
        topic: None,
        kind: Some(Kind::Approval),
        level: Level::Certain,
        what: Some("approve it".to_owned()),
        when: Some(When::AtLanding),
    };
    let others = 3;
    let own = OWNER_QUEUE_TASKS + 2;
    for index in 0..others + own {
        let creator = if index < others { hubot() } else { octocat() };
        service
            .create_task(
                project,
                &creator,
                &TaskRequest {
                    human_input: Some(asking.clone()),
                    not_duplicates: {
                        let number = u64::try_from(index).unwrap_or_default();
                        (number.saturating_sub(10).max(1)..=number).collect()
                    },
                    ..request(&format!("Ask {index}"), false)
                },
            )
            .await?;
    }

    // Act
    let octocat_asks = service.context(project, "OctoCat").await?;
    let hubot_asks = service.context(project, "hubot").await?;
    let board = service.board(project).await?;

    // Assert
    let creators = |context: &crate::service::Context| -> Vec<String> {
        context
            .board
            .owner_queue
            .iter()
            .map(|row| context.queue_creators[&row.task.number].clone())
            .collect()
    };
    let octocat_rows = creators(&octocat_asks);
    assert_eq!(octocat_rows.len(), OWNER_QUEUE_TASKS);
    assert!(
        octocat_rows.iter().all(|creator| creator == "octocat"),
        "the asker's own tasks fill the cap, though hubot's have the lower numbers"
    );
    assert_eq!(octocat_asks.queue_more_own, 2);
    assert_eq!(octocat_asks.queue_more_others, others);
    assert_eq!(
        octocat_asks.board.owner_queue_more, 5,
        "the board's count is the sum of both groups"
    );
    let hubot_rows = creators(&hubot_asks);
    assert_eq!(hubot_rows.len(), OWNER_QUEUE_TASKS);
    assert!(
        hubot_rows[..others]
            .iter()
            .all(|creator| creator == "hubot")
            && hubot_rows[others..]
                .iter()
                .all(|creator| creator == "octocat")
    );
    assert_eq!(hubot_asks.queue_more_own, 0);
    assert_eq!(
        hubot_asks.queue_more_others,
        own + others - OWNER_QUEUE_TASKS
    );
    assert_eq!(
        board.owner_queue.first().map(|row| row.task.number),
        Some(1),
        "the board lists no group first"
    );

    Ok(())
}

#[tokio::test]
async fn create_milestone_places_new_milestones_and_refuses_both_before_and_after() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;

    // Act
    let second = service
        .create_milestone(project, &octocat(), ("Second", "", &[]), &[], (None, None))
        .await?;
    let third = service
        .create_milestone(
            project,
            &octocat(),
            ("Third before M2", "", &[]),
            &[],
            (Some(2), None),
        )
        .await?;
    let fourth = service
        .create_milestone(
            project,
            &octocat(),
            ("Fourth after M1", "", &[]),
            &[],
            (None, Some(1)),
        )
        .await?;
    let both = service
        .create_milestone(
            project,
            &octocat(),
            ("Both", "", &[]),
            &[],
            (Some(1), Some(2)),
        )
        .await;
    let listed = harness.store.milestones(project).await?;

    // Assert
    assert_eq!(
        (second.position, third.position, fourth.position),
        (2, 2, 2)
    );
    assert!(matches!(
        both,
        Err(SyncError::Refused(Refusal::Invalid(message)))
            if message.contains("before") && message.contains("after")
    ));
    let positions: Vec<(u64, u64)> = listed
        .iter()
        .map(|milestone| (milestone.number, milestone.position))
        .collect();
    assert_eq!(positions, vec![(1, 1), (2, 4), (3, 3), (4, 2)]);

    Ok(())
}

#[tokio::test]
async fn move_milestone_places_milestones_and_refuses_invalid_moves() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    for title in ["Two", "Three"] {
        service
            .create_milestone(project, &octocat(), (title, "", &[]), &[], (None, None))
            .await?;
    }

    // Act
    let (moved, open) = service
        .move_milestone(project, &octocat(), 3, (Some(2), None), Some("s-1"))
        .await?;
    let noop = service
        .move_milestone(project, &octocat(), 3, (None, Some(1)), Some("s-1"))
        .await?;
    let both = service
        .move_milestone(project, &octocat(), 2, (Some(1), Some(3)), None)
        .await;
    let same = service
        .move_milestone(project, &octocat(), 2, (Some(2), None), None)
        .await;
    let listed = harness.store.milestones(project).await?;

    // Assert
    assert_eq!(moved.position, 2);
    assert_eq!(noop.0.position, 2);
    let open_numbers: Vec<u64> = open.iter().map(|milestone| milestone.number).collect();
    assert_eq!(open_numbers, vec![1, 3, 2]);
    assert!(matches!(both, Err(SyncError::Refused(Refusal::Invalid(_)))));
    assert!(matches!(same, Err(SyncError::Refused(Refusal::Invalid(_)))));
    let positions: Vec<(u64, u64)> = listed
        .iter()
        .map(|milestone| (milestone.number, milestone.position))
        .collect();
    assert_eq!(positions, vec![(1, 1), (2, 3), (3, 2)]);

    Ok(())
}

#[tokio::test]
async fn effective_position_lifts_dependency_across_work_and_closing_first_advances_next()
-> TestResult {
    // Arrange: M1 (pos 1) depends on M3 (pos 3), so M3 takes effective
    // position 1 and outranks M2 (pos 2) across context, roadmap, and queue.
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_milestone(project, &octocat(), ("Second", "", &[]), &[], (None, None))
        .await?;
    service
        .create_milestone(project, &octocat(), ("Third", "", &[]), &[], (None, None))
        .await?;
    service
        .edit_milestone_dependencies(
            project,
            &octocat(),
            1,
            (
                DependencyChange {
                    add: vec![3],
                    remove: Vec::new(),
                },
                None,
            ),
        )
        .await?;
    for (title, milestone) in [("T2", 2), ("T3", 3), ("T1", 1)] {
        service
            .create_task(
                project,
                &octocat(),
                &TaskRequest {
                    milestone,
                    ..request(title, false)
                },
            )
            .await?;
    }

    // Act
    let context = service.context(project, "octocat").await?;
    let roadmap = service.roadmap(project, None).await?;
    service
        .close_milestone(project, &octocat(), 3, MilestoneStatus::Done, None)
        .await?;
    let after_close = service.context(project, "octocat").await?;

    // Assert
    let context_order: Vec<u64> = context
        .board
        .milestones
        .iter()
        .map(|summary| summary.milestone.number)
        .collect();
    assert_eq!(context_order, [3, 1, 2]);
    let lane_order: Vec<u64> = roadmap.lanes.iter().map(|lane| lane.milestone).collect();
    assert_eq!(lane_order, [3, 1, 2]);
    assert_eq!(context.board.unclaimed[0].milestone, 3);
    let next_order: Vec<u64> = after_close
        .board
        .milestones
        .iter()
        .map(|summary| summary.milestone.number)
        .collect();
    assert_eq!(next_order, [1, 2]);
    assert_eq!(after_close.board.unclaimed[0].milestone, 1);

    Ok(())
}

#[tokio::test]
async fn only_a_submitted_idea_wakes_the_planning_worker() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let wake = Arc::new(tokio::sync::Notify::new());
    let service = harness
        .unplanned_service()
        .with_planner_wake(Some(Arc::clone(&wake)));
    let woken = || async {
        tokio::time::timeout(Duration::from_millis(50), wake.notified())
            .await
            .is_ok()
    };

    // Act
    let refused = service
        .submit_idea(&harness.project, "  ", &octocat())
        .await;
    let after_a_refusal = woken().await;
    service
        .submit_idea(&harness.project, "Add search", &octocat())
        .await?;
    let after_a_submission = woken().await;

    // Assert
    assert!(refused.is_err());
    assert!(!after_a_refusal);
    assert!(after_a_submission);

    Ok(())
}

#[tokio::test]
async fn a_project_plans_only_when_a_planner_runs_and_the_scope_allows_it() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let wake = || Some(Arc::new(tokio::sync::Notify::new()));
    let off = harness.unplanned_service();
    let everywhere = harness.unplanned_service().with_planner_wake(wake());
    let listed = harness
        .unplanned_service()
        .with_planner_wake(wake())
        .with_planning_scope(Arc::new(|id: &ProjectId| id.key.as_str() == PROJECT_KEY));
    let left_out = harness
        .unplanned_service()
        .with_planner_wake(wake())
        .with_planning_scope(Arc::new(|id: &ProjectId| id.key.as_str() != PROJECT_KEY));
    let scope_alone = harness
        .unplanned_service()
        .with_planning_scope(Arc::new(EveryProject));

    // Act
    let plans = [&off, &everywhere, &listed, &left_out, &scope_alone]
        .map(|service| service.plans(&harness.project));
    let runs = [&off, &everywhere, &left_out].map(SyncService::planner_runs);

    // Assert
    assert_eq!(plans, [false, true, true, false, false]);
    assert_eq!(runs, [false, true, true]);

    Ok(())
}

#[tokio::test]
async fn every_idea_use_case_refuses_a_project_that_does_not_plan() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let no_planner = harness.unplanned_service();
    let left_out = harness
        .unplanned_service()
        .with_planner_wake(Some(Arc::new(tokio::sync::Notify::new())))
        .with_planning_scope(Arc::new(|_: &ProjectId| false));
    let project = &harness.project;
    let submission = SubmitIdea {
        actor: actor(),
        text: "Add search".to_owned(),
    };

    for service in [&no_planner, &left_out] {
        // Act
        let submitted = service.submit_idea(project, "Add search", &octocat()).await;
        let submitted_for = service.submit_idea_for(project, &submission).await;
        let read = service.idea(project, "not-an-idea").await;
        let listed = service.ideas(project).await;
        let accepted = service
            .accept_idea_for(project, "not-an-idea", &accepting(None))
            .await;
        let rejected = service
            .reject_idea_for(project, "not-an-idea", &rejecting("No"))
            .await;

        // Assert
        assert!(refused_as(&submitted, &Refusal::PlanningOff));
        assert!(refused_as(&submitted_for, &Refusal::PlanningOff));
        assert!(refused_as(&read, &Refusal::PlanningOff));
        assert!(refused_as(&listed, &Refusal::PlanningOff));
        assert!(refused_as(&accepted, &Refusal::PlanningOff));
        assert!(refused_as(&rejected, &Refusal::PlanningOff));
    }
    assert!(
        harness.service.ideas(project).await?.ideas.is_empty(),
        "the planning service is untouched"
    );

    Ok(())
}

/// Returns the task of a proposal titled `title`, after the earlier tasks
/// at `after`.
fn proposed_task(title: &str, after: &[u64]) -> ProposedTask {
    ProposedTask {
        acceptance_criteria: vec![format!("{title} works")],
        brief: format!("Brief of {title}"),
        depends_on: Vec::new(),
        depends_on_new: after.to_vec(),
        human_input: Some(Forecast::none()),
        kind: TaskKind::Task,
        links: Vec::new(),
        repository: None,
        title: title.to_owned(),
    }
}

/// Returns a proposal of tasks titled `titles` under `milestone`, each
/// after the one before it.
fn proposal_of(milestone: ProposedMilestone, titles: &[&str]) -> Proposal {
    Proposal {
        milestone,
        questions: Vec::new(),
        tasks: titles
            .iter()
            .zip(0_u64..)
            .map(|(title, index)| {
                let after = if index == 0 { Vec::new() } else { vec![index] };

                proposed_task(title, &after)
            })
            .collect(),
    }
}

/// Returns the milestone a proposal creates.
fn creating_milestone() -> ProposedMilestone {
    ProposedMilestone::New(ProposedNewMilestone {
        acceptance_criteria: vec!["Search finds tasks".to_owned()],
        depends_on: vec![1],
        goal: "Find work".to_owned(),
        title: "Search".to_owned(),
    })
}

/// Takes the idea the owner submitted, has the planner propose `proposal`
/// for it, and returns its identifier.
async fn proposed_idea(harness: &Harness, proposal: &Proposal) -> Result<String, SyncError> {
    let taken = harness
        .service
        .submit_idea(&harness.project, "Search the seed list", &octocat())
        .await?;
    let id = IdeaId::parse(&taken.id)
        .ok_or_else(|| SyncError::Internal("not an idea identifier".into()))?;
    let waiting = harness.store.take_idea(TEST_NOW_MS).await?;
    assert_eq!(
        waiting.map(|waiting| waiting.idea.id),
        Some(taken.id.clone())
    );
    assert!(
        harness
            .store
            .propose_idea(&harness.project, &id, TEST_NOW_MS, proposal, TEST_NOW_MS)
            .await?
    );

    Ok(taken.id)
}

fn accepting(proposal: Option<Proposal>) -> AcceptIdea {
    AcceptIdea {
        actor: actor(),
        proposal,
    }
}

fn rejecting(reason: &str) -> RejectIdea {
    RejectIdea {
        actor: actor(),
        reason: reason.to_owned(),
    }
}

/// Returns the message of an invalid-value refusal, if `outcome` is one.
fn invalid_message<Value>(outcome: Result<Value, SyncError>) -> Option<String> {
    match outcome {
        Err(SyncError::Refused(Refusal::Invalid(message))) => Some(message),
        _ => None,
    }
}

/// Returns whether `outcome` is the refusal `refusal`.
fn refused_as<Value>(outcome: &Result<Value, SyncError>, refusal: &Refusal) -> bool {
    matches!(outcome, Err(SyncError::Refused(found)) if found == refusal)
}

#[tokio::test]
async fn the_owners_accept_creates_the_milestone_and_the_tasks_through_the_tools_functions()
-> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let proposal = proposal_of(
        creating_milestone(),
        &["Index the seed list", "Search the index"],
    );
    let id = proposed_idea(&harness, &proposal).await?;
    let woken = || async {
        tokio::time::timeout(Duration::from_millis(50), harness.wake.notified())
            .await
            .is_ok()
    };

    // Act
    let accepted = harness
        .service
        .accept_idea_for(&harness.project, &id, &accepting(None))
        .await?;
    let woke = woken().await;
    let milestones = harness.store.milestones(&harness.project).await?;
    let second = harness.store.task(&harness.project, 2, None).await?;

    // Assert
    assert_eq!(accepted.milestone, 2);
    assert_eq!(accepted.tasks, [1, 2]);
    assert_eq!(accepted.idea.state, IdeaState::Accepted);
    assert_eq!(accepted.idea.proposal, Some(proposal));
    assert_eq!(milestones[1].title, "Search");
    assert_eq!(milestones[1].depends_on, [1]);
    assert_eq!(milestones[1].acceptance_criteria, ["Search finds tasks"]);
    assert_eq!(second.milestone.number, 2);
    assert_eq!(second.depends_on, [1]);
    assert_eq!(
        second.entry.task.acceptance_criteria,
        ["Search the index works"]
    );
    assert!(woke, "new tasks wake the embedder");
    assert!(
        second
            .events
            .iter()
            .any(|event| event.kind == EventKind::TaskCreated && event.actor == "admin")
    );

    Ok(())
}

#[tokio::test]
async fn an_accept_lists_the_open_tasks_each_new_task_may_conflict_with() -> TestResult {
    // Arrange
    let (harness, engine) = embedding(Arc::new(Topics)).await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_task(project, &octocat(), &request("Reset a password", false))
        .await?;
    let throttle = TaskRequest {
        depends_on: vec![1],
        ..request("Throttle login", false)
    };
    service.create_task(project, &octocat(), &throttle).await?;
    service
        .create_task(project, &octocat(), &request("Release notes", false))
        .await?;
    embed_waiting(&harness, Arc::clone(&engine)).await?;
    let mut proposal = proposal_of(
        ProposedMilestone::Existing(1),
        &[
            "Lock out after failed logins",
            "Email a sign-in alert",
            "Expire login sessions",
        ],
    );
    proposal.tasks[0].depends_on = vec![2];
    proposal.tasks[2].depends_on_new.clear();
    let id = proposed_idea(&harness, &proposal).await?;

    // Act
    let accepted = service
        .accept_idea_for(project, &id, &accepting(None))
        .await?;

    // Assert
    assert_eq!(accepted.tasks, [4, 5, 6]);
    let lists: Vec<(u64, Vec<u64>, usize)> = accepted
        .related
        .iter()
        .map(|listed| {
            (
                listed.task,
                listed.related.iter().map(|task| task.number).collect(),
                listed.unchecked,
            )
        })
        .collect();
    assert_eq!(
        lists,
        [(4, vec![6], 0), (5, vec![6], 0), (6, vec![5, 4, 2], 0)],
        "@1 waits on #2 and #1 through it, @2 on @1, and @3 on nothing"
    );
    assert_eq!(
        accepted.related[0].related[0],
        RelatedTask {
            number: 6,
            reason: RelatedReason::CloseInMeaning,
            title: "Expire login sessions".to_owned(),
        }
    );

    Ok(())
}

#[tokio::test]
async fn an_accept_without_a_model_lists_by_title_and_reads_without_the_list() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    harness
        .service
        .create_task(
            &harness.project,
            &octocat(),
            &request("Reconnect the relay at once", false),
        )
        .await?;
    let proposal = proposal_of(
        ProposedMilestone::Existing(1),
        &["Wait a growing delay between relay reconnect attempts"],
    );
    let id = proposed_idea(&harness, &proposal).await?;

    // Act
    let accepted = harness
        .service
        .accept_idea_for(&harness.project, &id, &accepting(None))
        .await?;
    let mut earlier = serde_json::to_value(&accepted).expect("the answer serializes");
    let removed = earlier
        .as_object_mut()
        .and_then(|fields| fields.remove("related"));
    let read: IdeaAccepted = serde_json::from_value(earlier).expect("an earlier answer reads");

    // Assert
    assert_eq!(
        accepted.related,
        [PossiblyRelated {
            related: vec![RelatedTask {
                number: 1,
                reason: RelatedReason::SharesWords(vec![
                    "relay".to_owned(),
                    "reconnect".to_owned(),
                ]),
                title: "Reconnect the relay at once".to_owned(),
            }],
            task: 2,
            unchecked: 1,
        }]
    );
    assert_eq!(
        removed.map(|related| related[0]["related"][0]["reason"].clone()),
        Some(serde_json::json!({"shares_words": ["relay", "reconnect"]}))
    );
    assert_eq!(read.related, Vec::new(), "an earlier Sync's answer reads");
    assert_eq!(read.tasks, [2]);

    Ok(())
}

#[tokio::test]
async fn an_edited_proposal_is_checked_like_a_planners_and_then_applied() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let stored = proposal_of(ProposedMilestone::Existing(1), &["Index the seed list"]);
    let id = proposed_idea(&harness, &stored).await?;
    let mut too_many_questions = stored.clone();
    too_many_questions.questions = vec!["Why?".to_owned(); 11];
    let mut no_criteria = stored.clone();
    no_criteria.tasks[0].acceptance_criteria.clear();
    let edited = proposal_of(
        ProposedMilestone::Existing(1),
        &["Index the whole board", "Search the index"],
    );

    // Act
    let questions = harness
        .service
        .accept_idea_for(&harness.project, &id, &accepting(Some(too_many_questions)))
        .await;
    let criteria = harness
        .service
        .accept_idea_for(&harness.project, &id, &accepting(Some(no_criteria)))
        .await;
    let waiting = harness.service.idea(&harness.project, &id).await?;
    let accepted = harness
        .service
        .accept_idea_for(&harness.project, &id, &accepting(Some(edited.clone())))
        .await?;

    // Assert
    assert_eq!(
        invalid_message(questions).as_deref(),
        Some("questions must hold at most 10 questions")
    );
    assert!(
        invalid_message(criteria).is_some_and(|message| message.starts_with("@1: ")),
        "the first rule an edit breaks"
    );
    assert_eq!(waiting.state, IdeaState::Proposed);
    assert_eq!(waiting.proposal, Some(stored));
    assert_eq!(accepted.milestone, 1);
    assert_eq!(accepted.tasks, [1, 2]);
    assert_eq!(accepted.idea.proposal, Some(edited));

    Ok(())
}

#[tokio::test]
async fn a_proposal_the_rules_refuse_now_applies_nothing_and_says_why() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let stored = proposal_of(ProposedMilestone::Existing(1), &["Index the seed list"]);
    let id = proposed_idea(&harness, &stored).await?;
    harness
        .service
        .create_milestone(
            &harness.project,
            &octocat(),
            ("Later", "", &[]),
            &[],
            (None, None),
        )
        .await?;
    harness
        .service
        .close_milestone(
            &harness.project,
            &octocat(),
            2,
            MilestoneStatus::Canceled,
            None,
        )
        .await?;
    harness
        .service
        .create_task_as_administrator(&harness.project, &admin_task("Search the index"))
        .await?;
    let into_canceled = proposal_of(ProposedMilestone::Existing(2), &["Index the seed list"]);
    let duplicate = proposal_of(creating_milestone(), &["Search the index"]);
    let before = harness.store.milestones(&harness.project).await?;

    // Act
    let canceled = harness
        .service
        .accept_idea_for(&harness.project, &id, &accepting(Some(into_canceled)))
        .await;
    let repeated = harness
        .service
        .accept_idea_for(&harness.project, &id, &accepting(Some(duplicate)))
        .await;
    let read = harness.service.idea(&harness.project, &id).await?;
    let after = harness.store.milestones(&harness.project).await?;

    // Assert
    assert!(
        invalid_message(canceled).is_some_and(|message| message.starts_with("milestone")),
        "a canceled milestone takes no task"
    );
    assert!(
        matches!(
            repeated,
            Err(SyncError::Refused(Refusal::PossibleDuplicatesInCall(_)))
        ),
        "{repeated:?}"
    );
    assert_eq!(read.state, IdeaState::Proposed);
    assert_eq!(after, before, "no milestone was created");

    Ok(())
}

#[tokio::test]
async fn only_the_owner_decides_an_idea_that_is_proposed() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let proposal = proposal_of(ProposedMilestone::Existing(1), &["Index the seed list"]);
    let id = proposed_idea(&harness, &proposal).await?;
    let waiting = harness
        .service
        .submit_idea(&harness.project, "Not planned yet", &octocat())
        .await?;
    let member = access(STRANGER, OWNER, PROJECT_KEY)?;
    let service = &harness.service;

    // Act
    let member_accepts = service
        .accept_idea_for(&member, &id, &accepting(None))
        .await;
    let member_rejects = service
        .reject_idea_for(&member, &id, &rejecting("No"))
        .await;
    let accept_shape = service
        .accept_idea_for(&harness.project, "not-an-idea", &accepting(None))
        .await;
    let reject_shape = service
        .reject_idea_for(&harness.project, "not-an-idea", &rejecting(""))
        .await;
    let unplanned = service
        .accept_idea_for(&harness.project, &waiting.id, &accepting(None))
        .await;
    let rejected = service
        .reject_idea_for(&harness.project, &id, &rejecting("  Not\u{200b} now "))
        .await?;
    let accepts_rejected = service
        .accept_idea_for(&harness.project, &id, &accepting(None))
        .await;
    let rejects_again = service
        .reject_idea_for(&harness.project, &id, &rejecting("Again"))
        .await;

    // Assert
    assert!(refused_as(&member_accepts, &Refusal::NotOwner));
    assert!(refused_as(&member_rejects, &Refusal::NotOwner));
    assert!(refused_as(&accept_shape, &Refusal::IdeaNotFound));
    assert!(refused_as(&reject_shape, &Refusal::IdeaNotFound));
    assert!(refused_as(&unplanned, &Refusal::IdeaNotProposed));
    assert_eq!(rejected.state, IdeaState::Rejected);
    assert_eq!(rejected.proposal, Some(proposal));
    assert!(refused_as(&accepts_rejected, &Refusal::IdeaNotProposed));
    assert!(refused_as(&rejects_again, &Refusal::IdeaNotProposed));

    Ok(())
}

#[tokio::test]
async fn a_signed_access_token_acts_for_its_account_while_it_lives_and_for_no_project() -> TestResult
{
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let now_seconds = TEST_NOW_MS / 1_000;
    let live = FakeAccessTokens::token(OWNER, "octocat", now_seconds + 60);
    let expired = FakeAccessTokens::token(OWNER, "octocat", now_seconds);
    let blank_login = FakeAccessTokens::token(OWNER, "", now_seconds + 60);

    // Act
    let authenticated = service.authenticate_access_token(&FakeAccessTokens, &live);
    let after_expiry = service.authenticate_access_token(&FakeAccessTokens, &expired);
    let without_login = service.authenticate_access_token(&FakeAccessTokens, &blank_login);
    let unsigned = service.authenticate_access_token(&FakeAccessTokens, "ags_unsigned");

    // Assert
    assert_eq!(
        authenticated.map(|token| (token.account, token.project_key)),
        Some((octocat(), None))
    );
    assert_eq!(after_expiry, None);
    assert_eq!(without_login, None, "an account needs a login to name it");
    assert_eq!(unsigned, None);

    Ok(())
}

/// The pairs a milestone read lists as possibly conflicting, by number.
fn conflict_numbers(conflicts: &related::Pairs) -> Vec<(u64, u64)> {
    conflicts
        .pairs
        .iter()
        .map(|pair| (pair.older, pair.newer))
        .collect()
}

/// Files `title` under `milestone`, unclaimed, depending on `depends_on`.
async fn file_in(
    harness: &Harness,
    (title, milestone): (&str, u64),
    depends_on: &[u64],
) -> TestResult {
    harness
        .service
        .create_task(
            &harness.project,
            &octocat(),
            &TaskRequest {
                depends_on: depends_on.to_vec(),
                milestone,
                ..request(title, false)
            },
        )
        .await?;

    Ok(())
}

#[tokio::test]
async fn a_milestone_read_pairs_its_unordered_open_tasks_close_in_meaning() -> TestResult {
    // Arrange
    let (harness, engine) = embedding(Arc::new(Topics)).await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_milestone(project, &octocat(), ("Docs", "", &[]), &[], (None, None))
        .await?;
    for (title, milestone, depends_on) in [
        ("Login rate limit", 1, vec![]),
        ("Reset a password", 1, vec![]),
        ("Release notes", 1, vec![]),
        ("Sign-in audit log", 1, vec![1]),
        ("Password policy", 2, vec![]),
    ] {
        file_in(&harness, (title, milestone), &depends_on).await?;
    }
    embed_waiting(&harness, Arc::clone(&engine)).await?;

    // Act
    let read = service.read_milestone(project, 1).await?;

    // Assert
    assert_eq!(
        conflict_numbers(&read.conflicts),
        [(2, 4), (1, 2)],
        "#4 waits on #1, #3 is about another topic, and #5 is under another milestone"
    );
    assert!(
        read.conflicts
            .pairs
            .iter()
            .all(|pair| pair.reason == Reason::CloseInMeaning)
    );
    assert_eq!(read.conflicts.unchecked, 0);

    Ok(())
}

#[tokio::test]
async fn without_a_model_a_milestone_read_pairs_tasks_by_their_title_words() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    for (title, depends_on) in [
        ("Keep relay session tokens in the system keychain", vec![]),
        (
            "Save the relay session token in a plain config file",
            vec![],
        ),
        ("Add a health route", vec![]),
        (
            "Document how relay session tokens rotate each week",
            vec![1],
        ),
    ] {
        file_in(&harness, (title, 1), &depends_on).await?;
    }

    // Act
    let read = harness.service.read_milestone(&harness.project, 1).await?;

    // Assert
    assert_eq!(conflict_numbers(&read.conflicts), [(2, 4), (1, 2)]);
    assert_eq!(
        read.conflicts.pairs[1].reason,
        Reason::SharesWords(vec![
            "relay".to_owned(),
            "session".to_owned(),
            "tokens".to_owned()
        ])
    );
    assert_eq!(
        read.conflicts.unchecked, 5,
        "every pair but #1 and #4, which a dependency orders"
    );

    Ok(())
}

#[tokio::test]
async fn milestone_pairs_fall_back_to_titles_and_read_nothing_more_without_two_tasks() -> TestResult
{
    // Arrange
    let harness = Harness::new().await?;
    let project = &harness.project;
    harness
        .service
        .create_milestone(project, &octocat(), ("Docs", "", &[]), &[], (None, None))
        .await?;
    file_in(
        &harness,
        ("Keep relay tokens in the system keychain", 1),
        &[],
    )
    .await?;
    file_in(
        &harness,
        ("Write relay tokens to a plain config file", 1),
        &[],
    )
    .await?;
    file_in(&harness, ("Rotate the signing keys", 2), &[]).await?;
    let staleness = harness.service.staleness();
    let read = |number| {
        harness.store.roadmap(
            project,
            RoadmapScope::Milestone(number),
            Some(DoneWork::Fold),
            RoadmapLimits::ANSWER,
            staleness,
        )
    };
    let both = read(1).await?;
    let one = read(2).await?;
    let shown = |number| harness.service.read_milestone(project, number);
    let shown_both = shown(1).await?.open;
    let shown_one = shown(2).await?.open;
    let counted = RoadmapRead {
        open: OpenRead::Counted(Vec::new()),
        ..both.clone()
    };
    let queries = Arc::new(Queries::loading(Duration::from_secs(10)));
    queries.ready(Arc::new(Engine::new(Arc::new(Topics))));
    let failing = SyncService::new(
        Arc::new(FailingStore::default()),
        Arc::new(ManualClock::new()),
        Arc::new(CountingEntropy::default()),
        STALE_AFTER_MS,
        Arc::new(tokio::sync::Notify::new()),
    )
    .with_queries(queries);

    // Act
    let without_vectors = failing
        .milestone_conflicts(project, &shown_both, &both)
        .await;
    let alone = failing.milestone_conflicts(project, &shown_one, &one).await;
    let overflow = failing
        .milestone_conflicts(project, &shown_both, &counted)
        .await;

    // Assert
    assert_eq!(conflict_numbers(&without_vectors), [(1, 2)]);
    assert_eq!(without_vectors.unchecked, 1);
    assert_eq!(alone, related::Pairs::default());
    assert_eq!(overflow, related::Pairs::default());

    Ok(())
}

#[tokio::test]
async fn a_path_through_another_milestone_or_a_follow_up_keeps_two_tasks_from_pairing() -> TestResult
{
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_milestone(project, &octocat(), ("Docs", "", &[]), &[], (None, None))
        .await?;
    service
        .create_task(
            project,
            &octocat(),
            &TaskRequest {
                acceptance_criteria: Vec::new(),
                kind: TaskKind::Checkpoint,
                ..request("Plan where relay session tokens are kept", true)
            },
        )
        .await?;
    file_in(&harness, ("Add a health route", 2), &[1]).await?;
    file_in(
        &harness,
        ("Save the relay session token in a plain config file", 1),
        &[2],
    )
    .await?;
    service
        .create_task(
            project,
            &octocat(),
            &TaskRequest {
                follows_up: Some(1),
                ..request("Document how relay session tokens rotate each week", false)
            },
        )
        .await?;

    // Act
    let read = service.read_milestone(project, 1).await?;

    // Assert
    assert_eq!(
        conflict_numbers(&read.conflicts),
        [(3, 4)],
        "#3 waits on #1 through #2 of milestone 2, and #4 follows up the held checkpoint #1"
    );
    assert_eq!(read.conflicts.unchecked, 1);

    Ok(())
}

#[tokio::test]
async fn criteria_that_name_a_person_are_listed_for_a_task_that_an_agent_may_answer() -> TestResult
{
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let owner_confirms = vec![
        "Tests pass".to_owned(),
        "The owner confirms the pin move".to_owned(),
    ];
    let named = |title: &str, forecast: Forecast| TaskRequest {
        acceptance_criteria: owner_confirms.clone(),
        human_input: Some(forecast),
        ..request(title, false)
    };
    let required = Forecast {
        kind: Some(ag_sync_types::human_input::Kind::Approval),
        level: ag_sync_types::human_input::Level::Required,
        what: Some("Confirm the pin move?".to_owned()),
        topic: None,
        when: Some(ag_sync_types::human_input::When::AtLanding),
    };
    let likely = Forecast {
        level: ag_sync_types::human_input::Level::Likely,
        ..required.clone()
    };

    // Act
    let none = service
        .create_task(
            project,
            &octocat(),
            &named("Move the pin", Forecast::none()),
        )
        .await?;
    let forecast = service
        .create_task(
            project,
            &octocat(),
            &named("Rotate the keys", likely.clone()),
        )
        .await?;
    let plain = service
        .create_task(project, &octocat(), &request("Write the guide", false))
        .await?;
    let planned = service
        .create_tasks(
            project,
            &octocat(),
            &[
                PlannedRequest {
                    depends_on_new: Vec::new(),
                    request: named("Publish the notes", Forecast::none()),
                },
                PlannedRequest {
                    depends_on_new: Vec::new(),
                    request: named("Archive old sessions", required),
                },
            ],
        )
        .await?;
    let retitled = service
        .edit_task(
            project,
            &octocat(),
            1,
            (Some("Move the pin again"), None, None),
            (None, None),
            None,
        )
        .await?;
    let criteria = service
        .edit_task(
            project,
            &octocat(),
            1,
            (None, None, Some(&owner_confirms)),
            (None, None),
            None,
        )
        .await?;
    let cleared = service
        .edit_task(
            project,
            &octocat(),
            2,
            (None, None, None),
            (Some(Forecast::none()), None),
            None,
        )
        .await?;

    // Assert
    assert_eq!(none.person_findings.unforecast, [2]);
    assert_eq!(forecast.person_findings.unforecast, [2]);
    assert_eq!(plain.person_findings.unforecast, Vec::<usize>::new());
    let planned: Vec<Vec<usize>> = planned
        .into_iter()
        .map(|created| created.person_findings.unforecast)
        .collect();
    assert_eq!(planned, [vec![2], Vec::new()]);
    assert_eq!(retitled.person_findings.unforecast, Vec::<usize>::new());
    assert_eq!(criteria.person_findings.unforecast, [2]);
    assert_eq!(cleared.person_findings.unforecast, [2]);

    Ok(())
}
