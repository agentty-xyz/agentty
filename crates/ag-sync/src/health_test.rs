use ag_sync_types::health::{HealthLevel, Signal};
use ag_sync_types::human_input::{Forecast, Kind, Level, When};
use ag_sync_types::limit::{
    HEALTH_BLOCK_ACT_MS, HEALTH_BLOCK_WATCH_MS, HEALTH_CHAIN_ACT, HEALTH_CHAIN_WATCH,
    HEALTH_MILESTONE_QUIET_MS, HEALTH_QUESTION_ACT_MS, HEALTH_QUESTION_WATCH_MS,
};
use ag_sync_types::model::{MilestoneStatus, Parallel, TaskKind};
use ag_sync_types::review::ScheduleEdit;

use super::of;
use crate::body::{CreateTask, RecordHumanInput, SetReviewSchedule};
use crate::clock::Clock;
use crate::domain::block_wait::Named;
use crate::domain::refusal::SyncError;
use crate::domain::task::Staleness;
use crate::service::ParallelWork;
use crate::service::test_support::{Harness, PROJECT_KEY, STALE_AFTER_MS, actor, octocat, own};
use crate::store::Store;

/// Result type of the suite.
type TestResult = Result<(), SyncError>;

/// Returns a task of the harness's milestone 1, with `human_input` forecast.
fn task(title: &str, human_input: Option<Forecast>) -> CreateTask {
    CreateTask {
        acceptance_criteria: Vec::new(),
        actor: actor(),
        brief: String::new(),
        depends_on: Vec::new(),
        follows_up: None,
        found_in: None,
        human_input,
        kind: TaskKind::Task,
        links: Vec::new(),
        milestone: 1,
        repository: None,
        session: None,
        research: None,
        title: title.to_owned(),
    }
}

/// Returns a forecast that a person's decision is likely needed.
fn question() -> Forecast {
    Forecast {
        topic: None,
        kind: Some(Kind::Decision),
        level: Level::Likely,
        what: Some("pick the model".to_owned()),
        when: Some(When::BeforeStart),
    }
}

/// Returns the figures of a chain of `chain_length` tasks.
fn derived(chain_length: u64, at_least: bool) -> ParallelWork {
    ParallelWork::Derived {
        at_least,
        figures: Parallel {
            chain_length,
            chain_ties: false,
            most_waited_on: Vec::new(),
            open: chain_length,
            ready: 1,
            sets_chain: Vec::new(),
            wave_widths: Vec::new(),
            widest_wave: None,
        },
    }
}

#[tokio::test]
async fn a_project_with_nothing_wrong_reads_ok() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    service
        .create_task_as_administrator(&own(PROJECT_KEY)?, &task("Fresh", None))
        .await?;
    harness.clock.advance(60_000);

    // Act
    let context = service.context(&harness.project, "octocat").await?;
    let status = service.status(&own(PROJECT_KEY)?).await?;

    // Assert
    assert_eq!(context.health.level, HealthLevel::Ok);
    assert_eq!(context.health.raised(), Vec::new());
    assert_eq!(context.health.longest_chain, 1);
    assert_eq!(status.health, Some(context.health));

    Ok(())
}

#[tokio::test]
async fn a_stale_claim_raises_the_level() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_task_as_administrator(&own(PROJECT_KEY)?, &task("Held", None))
        .await?;
    service
        .claim_task(project, &octocat(), 1, Some("studio"), false, None)
        .await?;

    // Act
    let live = service.context(project, "octocat").await?;
    harness.clock.advance(STALE_AFTER_MS + 1);
    let stale = service.context(project, "octocat").await?;

    // Assert
    assert_eq!(live.health.stale_claims, 0);
    assert_eq!(live.health.level, HealthLevel::Ok);
    assert_eq!(stale.health.stale_claims, 1);
    assert_eq!(stale.health.level, HealthLevel::Watch);
    assert_eq!(
        stale.health.raised(),
        [(Signal::StaleClaims, HealthLevel::Watch)]
    );

    Ok(())
}

#[tokio::test]
async fn a_block_raises_the_level_by_its_age_and_an_unblock_clears_it() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_task_as_administrator(&own(PROJECT_KEY)?, &task("Stuck", None))
        .await?;
    service
        .set_task_blocked(
            project,
            &octocat(),
            1,
            (Some("Waits on the vendor"), None),
            Named::default(),
            None,
        )
        .await?;

    // Act
    harness.clock.advance(HEALTH_BLOCK_WATCH_MS - 1);
    let fresh = service.context(project, "octocat").await?;
    harness.clock.advance(1);
    let watch = service.context(project, "octocat").await?;
    harness
        .clock
        .advance(HEALTH_BLOCK_ACT_MS - HEALTH_BLOCK_WATCH_MS);
    let act = service.context(project, "octocat").await?;
    service
        .set_task_blocked(project, &octocat(), 1, (None, None), Named::default(), None)
        .await?;
    let cleared = service.context(project, "octocat").await?;

    // Assert
    assert_eq!(fresh.health.level, HealthLevel::Ok);
    assert_eq!(watch.health.level, HealthLevel::Watch);
    assert_eq!(act.health.level, HealthLevel::Act);
    assert_eq!(act.health.oldest_block_age_ms, Some(HEALTH_BLOCK_ACT_MS));
    assert_eq!(cleared.health.oldest_block_age_ms, None);

    Ok(())
}

#[tokio::test]
async fn an_unanswered_question_raises_the_level_by_its_age_until_it_is_answered() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    harness.every_question_waits().await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .create_task_as_administrator(&own(PROJECT_KEY)?, &task("Which model", Some(question())))
        .await?;
    service
        .create_task_as_administrator(&own(PROJECT_KEY)?, &task("No question", None))
        .await?;

    // Act
    harness.clock.advance(HEALTH_QUESTION_WATCH_MS);
    let watch = service.context(project, "octocat").await?;
    harness
        .clock
        .advance(HEALTH_QUESTION_ACT_MS - HEALTH_QUESTION_WATCH_MS);
    let act = service.context(project, "octocat").await?;
    service
        .record_human_input_for(
            project,
            1,
            &RecordHumanInput {
                actor: actor(),
                text: "Use Opus".to_owned(),
            },
        )
        .await?;
    let answered = service.context(project, "octocat").await?;

    // Assert
    assert_eq!(watch.health.unanswered_questions, 1);
    assert_eq!(watch.health.level, HealthLevel::Watch);
    assert_eq!(act.health.level, HealthLevel::Act);
    assert_eq!(
        act.health.oldest_question_age_ms,
        Some(HEALTH_QUESTION_ACT_MS)
    );
    assert_eq!(answered.health.unanswered_questions, 0);

    Ok(())
}

#[tokio::test]
async fn where_agents_decide_only_a_question_that_needs_a_person_raises_the_level() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let create = |title: &'static str, forecast: Forecast| async move {
        service
            .create_task_as_administrator(&own(PROJECT_KEY)?, &task(title, Some(forecast)))
            .await
    };
    create("An agent decides", question()).await?;
    harness.clock.advance(HEALTH_QUESTION_ACT_MS);
    let decidable = service.context(project, "octocat").await?;
    create(
        "A person answers",
        Forecast {
            kind: Some(Kind::Access),
            ..question()
        },
    )
    .await?;

    // Act
    harness.clock.advance(HEALTH_QUESTION_WATCH_MS);
    let mixed = service.context(project, "octocat").await?;
    harness.every_question_waits().await?;
    let switched_off = service.context(project, "octocat").await?;

    // Assert
    assert_eq!(decidable.health.unanswered_questions, 0);
    assert_eq!(decidable.health.level, HealthLevel::Ok);
    assert_eq!(mixed.health.unanswered_questions, 1);
    assert_eq!(
        mixed.health.oldest_question_age_ms,
        Some(HEALTH_QUESTION_WATCH_MS),
        "the older question is the agent's to decide"
    );
    assert_eq!(mixed.health.level, HealthLevel::Watch);
    assert_eq!(switched_off.health.unanswered_questions, 2);
    assert_eq!(switched_off.health.level, HealthLevel::Act);

    Ok(())
}

#[tokio::test]
async fn an_open_milestone_with_no_activity_drifts_unless_it_waits_or_is_closed() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let create = |title: &'static str, depends_on: &'static [u64]| async move {
        service
            .create_milestone(
                project,
                &octocat(),
                (title, "Goal.", &[]),
                depends_on,
                (None, None),
            )
            .await
    };
    create("Waits on the first", &[1]).await?;
    create("Closed later", &[]).await?;
    service
        .close_milestone(project, &octocat(), 3, MilestoneStatus::Canceled, None)
        .await?;

    // Act
    harness.clock.advance(HEALTH_MILESTONE_QUIET_MS - 1);
    let moving = service.context(project, "octocat").await?;
    harness.clock.advance(1);
    let drifting = service.context(project, "octocat").await?;

    // Assert
    assert_eq!(moving.health.level, HealthLevel::Ok);
    assert_eq!(moving.health.drifting_milestones, Vec::<u64>::new());
    assert_eq!(drifting.health.drifting_milestones, [1]);
    assert_eq!(drifting.health.level, HealthLevel::Watch);

    Ok(())
}

#[tokio::test]
async fn an_activity_on_a_milestone_keeps_it_from_drifting() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    harness.clock.advance(HEALTH_MILESTONE_QUIET_MS - 1);
    service
        .create_task_as_administrator(&own(PROJECT_KEY)?, &task("Late work", None))
        .await?;

    // Act
    harness.clock.advance(HEALTH_MILESTONE_QUIET_MS - 1);
    let context = service.context(project, "octocat").await?;

    // Assert
    assert_eq!(context.health.drifting_milestones, Vec::<u64>::new());

    Ok(())
}

#[tokio::test]
async fn the_chain_of_the_roadmap_sets_the_chain_signal() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let project = &harness.project;
    harness
        .service
        .create_task_as_administrator(&own(PROJECT_KEY)?, &task("Only one", None))
        .await?;
    let staleness = Staleness {
        now_ms: harness.clock.now_ms(),
        stale_after_ms: STALE_AFTER_MS,
    };
    let overview = harness.store.overview(project, 0, 0, staleness).await?;
    let health = |parallel: ParallelWork| of(&overview, staleness, &parallel, &[], 0);

    // Act
    let unread = health(ParallelWork::Unread);
    let independent = health(ParallelWork::Independent { open: 4 });
    let none = health(ParallelWork::Independent { open: 0 });
    let short = health(derived(HEALTH_CHAIN_WATCH - 1, false));
    let long = health(derived(HEALTH_CHAIN_WATCH, true));
    let longer = health(derived(HEALTH_CHAIN_ACT, false));

    // Assert
    assert_eq!(unread.longest_chain, 0);
    assert_eq!(independent.longest_chain, 1);
    assert_eq!(none.longest_chain, 0);
    assert_eq!(short.level, HealthLevel::Ok);
    assert_eq!(long.level, HealthLevel::Watch);
    assert!(long.chain_passes_checkpoint);
    assert_eq!(longer.level, HealthLevel::Act);

    Ok(())
}

#[tokio::test]
async fn the_longest_chain_of_dependencies_is_read_from_the_roadmap() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    for (title, depends_on) in [("First", vec![]), ("Second", vec![1]), ("Third", vec![2])] {
        service
            .create_task_as_administrator(
                &own(PROJECT_KEY)?,
                &CreateTask {
                    depends_on,
                    ..task(title, None)
                },
            )
            .await?;
    }

    // Act
    let context = service.context(&harness.project, "octocat").await?;

    // Assert
    assert_eq!(context.health.longest_chain, 3);
    assert!(!context.health.chain_passes_checkpoint);
    assert_eq!(context.health.level, HealthLevel::Ok);

    Ok(())
}

#[tokio::test]
async fn started_work_reads_alike_in_the_context_the_status_and_the_daily_record() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    for title in ["One", "Two", "Three"] {
        service
            .create_task_as_administrator(&own(PROJECT_KEY)?, &task(title, None))
            .await?;
    }
    for number in 1..=3 {
        let claimed = service
            .claim_task(project, &octocat(), number, Some("studio"), false, None)
            .await?;
        service
            .release_task(project, &octocat(), number, &claimed.claim_id, None)
            .await?;
    }
    for title in ["Home of the reviews", "Nothing filed"] {
        service
            .create_milestone(
                project,
                &octocat(),
                (title, "Goal.", &[]),
                &[],
                (None, None),
            )
            .await?;
    }
    let reviews_live_in_the_second = SetReviewSchedule {
        actor: actor(),
        edit: ScheduleEdit {
            enabled: Some(true),
            milestone: Some(2),
            ..ScheduleEdit::default()
        },
    };
    service
        .set_review_schedule(project, "security", &reviews_live_in_the_second)
        .await?;
    harness.clock.advance(HEALTH_BLOCK_WATCH_MS);

    // Act
    let context = service.context(project, "octocat").await?;
    let status = service.status(&own(PROJECT_KEY)?).await?;
    let record = service.board_health(project).await?;

    // Assert
    assert_eq!(context.health.started_tasks, 3);
    assert_eq!(
        context.health.oldest_started_task_age_ms,
        Some(HEALTH_BLOCK_WATCH_MS)
    );
    assert_eq!(context.health.started_milestones, 1);
    assert_eq!(context.health.milestones_without_open_tasks, 1);
    assert_eq!(
        context.health.raised(),
        [(Signal::UnheldTasks, HealthLevel::Act)]
    );
    assert_eq!(status.health.as_ref(), Some(&context.health));
    assert_eq!(record, context.health);

    Ok(())
}
