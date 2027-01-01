//! The use cases of workers over the in-memory store and a manual clock.

use ag_sync_types::human_input::{Forecast, Kind, Level, When};
use ag_sync_types::limit::{
    UNSETTLED_CLAIM_MS, WORKER_OFFLINE_AFTER_MS, WORKER_PROJECTS_READ_MAX, WORKERS_MAX,
};
use ag_sync_types::model::TaskKind;
use ag_sync_types::worker::{MemoryPressure, NoSlots, RunningTask, WorkerReport};

use super::TaskRequest;
use super::test_support::{Harness, OWNER, STALE_AFTER_MS, actor, failing_service, hubot, octocat};
use crate::body::{CreateProject, WorkerNext, WorkerTask};
use crate::clock::Clock;
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::project::{Project, ProjectAccess, ProjectId, ProjectKey};
use crate::domain::refusal::{Refusal, SyncError};
use crate::store::{Seed, Store};

/// Result type of the suite.
type TestResult = Result<(), SyncError>;

fn report(name: &str, pool: &str) -> WorkerReport {
    WorkerReport {
        cores: 8,
        disk_floor_gb: None,
        disk_free_gb: 120,
        disk_total_gb: 500,
        load_1m: 2.5,
        load_5m: 2.0,
        load_15m: 1.5,
        max_slots: 4,
        memory_pressure: MemoryPressure::Normal,
        name: name.to_owned(),
        pool: pool.to_owned(),
        repositories: vec!["octo/widgets".to_owned()],
    }
}

#[tokio::test]
async fn a_report_answers_the_worker_and_the_workers_of_its_pool() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let account = octocat().github_id;
    service
        .report_worker(account, report("laptop", "home"))
        .await?;
    service
        .report_worker(account, report("desk", "Office"))
        .await?;
    service
        .report_worker(hubot().github_id, report("tower", "home"))
        .await?;
    harness.clock.advance(WORKER_OFFLINE_AFTER_MS + 1);

    // Act
    let reported = service
        .report_worker(account, report("Studio", "HOME"))
        .await?;

    // Assert
    assert_eq!(reported.worker.report, report("Studio", "HOME"));
    assert_eq!(reported.worker.free_slots, 4);
    assert!(reported.worker.online);
    let pool: Vec<(&str, bool)> = reported
        .pool
        .iter()
        .map(|worker| (worker.report.name.as_str(), worker.online))
        .collect();
    assert_eq!(pool, [("laptop", false), ("Studio", true)]);

    Ok(())
}

#[tokio::test]
async fn a_malformed_report_is_refused_naming_its_field_and_stores_nothing() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let account = octocat().github_id;

    // Act
    let refused = service
        .report_worker(account, report("two words", "home"))
        .await;
    let listed = service.workers(account).await?;

    // Assert
    assert!(
        matches!(refused, Err(SyncError::Refused(Refusal::Invalid(message))) if message.starts_with("name "))
    );
    assert_eq!(listed.value, Vec::new());

    Ok(())
}

#[tokio::test]
async fn a_name_of_dots_alone_is_refused_naming_its_field() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let account = octocat().github_id;

    for (name, pool, field) in [
        (".", "home", "name "),
        ("..", "home", "name "),
        ("...", "home", "name "),
        ("laptop", "..", "pool "),
    ] {
        // Act
        let refused = service.report_worker(account, report(name, pool)).await;

        // Assert
        assert!(
            matches!(&refused, Err(SyncError::Refused(Refusal::Invalid(message))) if message.starts_with(field)),
            "{name:?} {pool:?}: {refused:?}"
        );
    }
    assert_eq!(service.workers(account).await?.value, Vec::new());

    Ok(())
}

#[tokio::test]
async fn the_fifty_first_worker_is_refused() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let account = octocat().github_id;
    for number in 0..WORKERS_MAX {
        service
            .report_worker(account, report(&format!("machine-{number}"), "home"))
            .await?;
    }

    // Act
    let refused = service
        .report_worker(account, report("one-more", "home"))
        .await;

    // Assert
    assert!(matches!(
        refused,
        Err(SyncError::Refused(Refusal::LimitReached(_)))
    ));
    assert_eq!(service.workers(account).await?.value.len(), WORKERS_MAX);

    Ok(())
}

#[tokio::test]
async fn workers_read_online_and_offline_and_an_offline_one_is_removed() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let account = octocat().github_id;
    service
        .report_worker(account, report("laptop", "home"))
        .await?;
    harness.clock.advance(WORKER_OFFLINE_AFTER_MS);
    service
        .report_worker(account, report("desk", "home"))
        .await?;
    let online = service.remove_worker(account, "LAPTOP").await;
    harness.clock.advance(1);

    // Act
    let listed = service.workers(account).await?;
    let removed = service.remove_worker(account, "laptop").await;
    let after = service.workers(account).await?;

    // Assert
    assert!(matches!(
        online,
        Err(SyncError::Refused(Refusal::WorkerOnline(name))) if name == "laptop"
    ));
    assert_eq!(listed.read_at_ms, TEST_NOW_MS + WORKER_OFFLINE_AFTER_MS + 1);
    let states: Vec<(&str, bool)> = listed
        .value
        .iter()
        .map(|worker| (worker.report.name.as_str(), worker.online))
        .collect();
    assert_eq!(states, [("desk", true), ("laptop", false)]);
    assert!(removed.is_ok());
    assert_eq!(after.value.len(), 1);

    Ok(())
}

/// The repository the workers of the next-task tests have checked out.
const WIDGETS: &str = "octo/widgets";

/// Returns a task of milestone 1 titled `title`, done in `repository`.
fn task(title: &str, repository: Option<&str>) -> TaskRequest {
    TaskRequest {
        research: ag_sync_types::research::Draft::default(),
        acceptance_criteria: vec!["It works".to_owned()],
        brief: format!("Goal of {title}"),
        claim: false,
        depends_on: Vec::new(),
        follows_up: None,
        found_in: None,
        human_input: Some(Forecast::none()),
        kind: TaskKind::Task,
        links: Vec::new(),
        milestone: 1,
        not_duplicates: Vec::new(),
        repository: repository.map(str::to_owned),
        session: None,
        title: title.to_owned(),
        worker: None,
    }
}

/// Returns a task of milestone 1 titled `title` that `octocat` claims for
/// its worker `worker`.
fn held(title: &str, worker: &str) -> TaskRequest {
    TaskRequest {
        claim: true,
        worker: Some(worker.to_owned()),
        ..task(title, None)
    }
}

/// Returns a forecast that a person must answer before the task starts.
fn required_first() -> Forecast {
    Forecast {
        kind: Some(Kind::Decision),
        level: Level::Required,
        topic: None,
        what: Some("Which flag name should it use?".to_owned()),
        when: Some(When::BeforeStart),
    }
}

/// Files `request` in `project` as `octocat` and returns its number.
async fn file(
    harness: &Harness,
    project: &ProjectAccess,
    request: TaskRequest,
) -> Result<u64, SyncError> {
    let created = harness
        .service
        .create_task(project, &octocat(), &request)
        .await?;

    Ok(created.task.number)
}

/// Creates the project `key` of `octocat` that lists `repositories`, with
/// its open milestone 1.
async fn project(
    harness: &Harness,
    key: &str,
    repositories: &[&str],
) -> Result<ProjectAccess, SyncError> {
    let created = Project::new(
        OWNER,
        &CreateProject {
            actor: actor(),
            key: key.to_owned(),
            name: key.to_owned(),
            repositories: repositories.iter().map(|name| (*name).to_owned()).collect(),
        },
        harness.clock.now_ms(),
    )?;
    harness
        .store
        .create_project(created, Seed::default())
        .await?;
    let access = ProjectAccess {
        member: OWNER,
        project: ProjectId {
            key: ProjectKey::parse(key)?,
            owner: OWNER,
        },
    };
    harness
        .service
        .create_milestone(
            &access,
            &octocat(),
            ("Work", "Do it", &[]),
            &[],
            (None, None),
        )
        .await?;

    Ok(access)
}

/// Makes the harness's project list `repositories`.
async fn list(harness: &Harness, repositories: &[&str]) -> TestResult {
    let add: Vec<String> = repositories.iter().map(|name| (*name).to_owned()).collect();
    harness
        .service
        .change_repositories(&harness.project, &octocat(), (&add, &[]), None)
        .await?;

    Ok(())
}

/// Returns the number the answer of a report names, or none.
fn taken(next: &WorkerNext) -> Option<(&str, u64)> {
    match next {
        WorkerNext::Take(task) => Some((task.project.as_str(), task.number)),
        WorkerNext::NoSlots(_) | WorkerNext::NothingReady | WorkerNext::Settle(_) => None,
    }
}

#[tokio::test]
async fn without_a_free_slot_a_report_answers_why_and_reads_no_project() -> TestResult {
    // Arrange
    let service = failing_service(None);
    let loaded = WorkerReport {
        load_1m: 8.0,
        ..report("studio", "home")
    };
    let pressed = WorkerReport {
        memory_pressure: MemoryPressure::Warn,
        ..report("studio", "home")
    };
    let full = WorkerReport {
        disk_free_gb: 10,
        ..report("studio", "home")
    };

    // Act
    let answers = [
        service.next_for_worker(OWNER, &loaded, 0).await?,
        service.next_for_worker(OWNER, &pressed, 0).await?,
        service.next_for_worker(OWNER, &full, 0).await?,
        service
            .next_for_worker(OWNER, &report("studio", "home"), 4)
            .await?,
    ];
    let with_a_slot = service
        .next_for_worker(OWNER, &report("studio", "home"), 3)
        .await;

    // Assert
    assert_eq!(
        answers,
        [
            WorkerNext::NoSlots(NoSlots::Load),
            WorkerNext::NoSlots(NoSlots::Memory),
            WorkerNext::NoSlots(NoSlots::Disk),
            WorkerNext::NoSlots(NoSlots::Busy),
        ]
    );
    assert!(matches!(with_a_slot, Err(SyncError::Internal(_))));

    Ok(())
}

#[tokio::test]
async fn a_report_answers_the_top_ready_task_the_worker_takes_in_the_contexts_order() -> TestResult
{
    // Arrange
    let harness = Harness::new().await?;
    let project = harness.project.clone();
    file(&harness, &project, task("Write the onboarding guide", None)).await?;
    list(&harness, &[WIDGETS, "acme/app"]).await?;
    file(
        &harness,
        &project,
        TaskRequest {
            kind: TaskKind::Checkpoint,
            acceptance_criteria: Vec::new(),
            ..task("Decide the keepalive design", Some(WIDGETS))
        },
    )
    .await?;
    file(
        &harness,
        &project,
        task("Speed up the recipe view", Some("acme/app")),
    )
    .await?;
    file(
        &harness,
        &project,
        TaskRequest {
            human_input: Some(required_first()),
            ..task("Rotate the signing key", Some(WIDGETS))
        },
    )
    .await?;
    let plain = file(
        &harness,
        &project,
        task("Cache the oven state", Some(WIDGETS)),
    )
    .await?;
    let chained = file(
        &harness,
        &project,
        task("Add a widget export", Some(WIDGETS)),
    )
    .await?;
    file(
        &harness,
        &project,
        TaskRequest {
            depends_on: vec![chained],
            ..task("Publish the export format", Some(WIDGETS))
        },
    )
    .await?;
    let service = &harness.service;
    let before = service.context(&project, "octocat").await?;

    // Act
    let first = service
        .report_worker(OWNER, report("studio", "home"))
        .await?;
    service
        .claim_task(
            &project,
            &octocat(),
            chained,
            Some("studio-session"),
            false,
            None,
        )
        .await?;
    let after = service.context(&project, "octocat").await?;
    let second = service
        .report_worker(OWNER, report("studio", "home"))
        .await?;

    // Assert
    let ready = |context: &super::Context| -> Vec<u64> {
        context
            .board
            .unclaimed
            .iter()
            .map(|task| task.number)
            .collect()
    };
    assert_eq!(ready(&before), [chained, 1, 3, plain]);
    assert_eq!(ready(&after), [1, 3, plain]);
    assert_eq!(
        first.next,
        WorkerNext::Take(WorkerTask {
            number: chained,
            project: "acme".to_owned(),
            repository: WIDGETS.to_owned(),
            title: "Add a widget export".to_owned(),
        })
    );
    assert_eq!(taken(&second.next), Some(("acme", plain)));

    Ok(())
}

#[tokio::test]
async fn a_report_answers_a_task_of_the_next_project_by_key_that_it_serves() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    file(
        &harness,
        &harness.project.clone(),
        task("Write the guide", None),
    )
    .await?;
    list(&harness, &[WIDGETS]).await?;
    let unserved = project(&harness, "aaa", &["acme/app"]).await?;
    file(
        &harness,
        &unserved,
        task("Speed up the view", Some("acme/app")),
    )
    .await?;
    let served = project(&harness, "beta", &["Octo/Widgets"]).await?;
    let number = file(
        &harness,
        &served,
        task("Cache the oven", Some("octo/WIDGETS")),
    )
    .await?;

    // Act
    let reported = harness
        .service
        .report_worker(OWNER, report("studio", "home"))
        .await?;

    // Assert
    assert_eq!(taken(&reported.next), Some(("beta", number)));

    Ok(())
}

#[tokio::test]
async fn a_report_reads_at_most_ten_served_projects_and_then_says_nothing_is_ready() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    for index in 0..WORKER_PROJECTS_READ_MAX {
        project(&harness, &format!("p{index:02}"), &[WIDGETS]).await?;
    }
    let last = project(&harness, "pzz", &[WIDGETS]).await?;
    file(&harness, &last, task("Cache the oven", Some(WIDGETS))).await?;
    let elsewhere = WorkerReport {
        repositories: vec!["acme/app".to_owned()],
        ..report("desk", "home")
    };

    // Act
    let reported = harness
        .service
        .report_worker(OWNER, report("studio", "home"))
        .await?;
    let unserved = harness.service.report_worker(OWNER, elsewhere).await?;

    // Assert
    assert_eq!(reported.next, WorkerNext::NothingReady);
    assert_eq!(unserved.next, WorkerNext::NothingReady);

    Ok(())
}

#[tokio::test]
async fn projects_the_worker_does_not_serve_do_not_count_toward_the_read_cap() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    for index in 0..WORKER_PROJECTS_READ_MAX {
        let unserved = project(&harness, &format!("a{index:02}"), &["acme/app"]).await?;
        file(
            &harness,
            &unserved,
            task("Speed up the view", Some("acme/app")),
        )
        .await?;
    }
    let served = project(&harness, "zz", &[WIDGETS]).await?;
    let number = file(&harness, &served, task("Cache the oven", Some(WIDGETS))).await?;

    // Act
    let reported = harness
        .service
        .report_worker(OWNER, report("studio", "home"))
        .await?;

    // Assert
    assert_eq!(taken(&reported.next), Some(("zz", number)));

    Ok(())
}

#[tokio::test]
async fn two_reports_answer_the_same_task_until_one_claim_takes_it() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let project = harness.project.clone();
    list(&harness, &[WIDGETS]).await?;
    let first = file(
        &harness,
        &project,
        task("Cache the oven state", Some(WIDGETS)),
    )
    .await?;
    let second = file(
        &harness,
        &project,
        task("Add a widget export", Some(WIDGETS)),
    )
    .await?;
    let service = &harness.service;
    let studio = service
        .report_worker(OWNER, report("studio", "home"))
        .await?;
    let desk = service.report_worker(OWNER, report("desk", "home")).await?;
    service
        .claim_task(
            &project,
            &octocat(),
            first,
            Some("studio-session"),
            false,
            None,
        )
        .await?;

    // Act
    let lost = service
        .claim_task(
            &project,
            &octocat(),
            first,
            Some("desk-session"),
            false,
            None,
        )
        .await;
    let again = service.report_worker(OWNER, report("desk", "home")).await?;

    // Assert
    assert_eq!(taken(&studio.next), Some(("acme", first)));
    assert_eq!(taken(&desk.next), Some(("acme", first)));
    assert!(matches!(
        lost,
        Err(SyncError::Refused(Refusal::TaskHeld { .. }))
    ));
    assert_eq!(taken(&again.next), Some(("acme", second)));

    Ok(())
}

#[tokio::test]
async fn a_worker_runs_its_live_claims_and_a_stale_one_uses_no_slot() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let account = octocat().github_id;
    service
        .report_worker(account, report("Studio", "home"))
        .await?;
    service
        .create_task(project, &octocat(), &held("Quiet", "studio"))
        .await?;
    service
        .create_task(project, &octocat(), &task("Busy", None))
        .await?;
    harness.clock.advance(STALE_AFTER_MS + 1);
    let claimed = service
        .claim_task(project, &octocat(), 2, None, false, Some("STUDIO"))
        .await?;

    // Act
    let reported = service
        .report_worker(account, report("Studio", "home"))
        .await?;
    let listed = service.workers(account).await?;

    // Assert
    assert_eq!(
        claimed
            .task
            .holder
            .and_then(|holder| holder.worker)
            .as_deref(),
        Some("Studio")
    );
    assert_eq!(
        reported.worker.running,
        [
            RunningTask {
                number: 1,
                project: "acme".to_owned(),
                stale: true,
                title: "Quiet".to_owned(),
            },
            RunningTask {
                number: 2,
                project: "acme".to_owned(),
                stale: false,
                title: "Busy".to_owned(),
            },
        ]
    );
    assert_eq!(reported.worker.free_slots, 3);
    assert_eq!(reported.pool[0].running, reported.worker.running);
    assert_eq!(listed.value[0].running, reported.worker.running);

    Ok(())
}

#[tokio::test]
async fn a_report_counts_only_the_fresh_claims_of_its_worker_toward_its_slots() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let full = WorkerReport {
        max_slots: 1,
        ..report("Studio", "home")
    };
    service.report_worker(OWNER, full.clone()).await?;
    service
        .create_task(project, &octocat(), &held("Busy", "studio"))
        .await?;

    // Act
    let busy = service.report_worker(OWNER, full.clone()).await?;
    harness.clock.advance(STALE_AFTER_MS + 1);
    let quiet = service.report_worker(OWNER, full).await?;

    // Assert
    assert_eq!(busy.next, WorkerNext::NoSlots(NoSlots::Busy));
    assert_eq!(quiet.next, WorkerNext::NothingReady);

    Ok(())
}

#[tokio::test]
async fn a_claim_or_creation_naming_a_worker_the_account_lacks_is_refused() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    service
        .report_worker(hubot().github_id, report("tower", "home"))
        .await?;
    service
        .create_task(project, &octocat(), &task("Open", None))
        .await?;
    let loose = TaskRequest {
        worker: Some("tower".to_owned()),
        ..task("Loose", None)
    };

    // Act
    let claimed = service
        .claim_task(project, &octocat(), 1, None, false, Some("tower"))
        .await;
    let created = service
        .create_task(project, &octocat(), &held("Held", "tower"))
        .await;
    let unclaimed = service.create_task(project, &octocat(), &loose).await;

    // Assert
    let names_worker = |outcome: &Result<_, SyncError>| {
        matches!(
            outcome,
            Err(SyncError::Refused(Refusal::Invalid(message))) if message.starts_with("worker ")
        )
    };
    assert!(names_worker(&claimed.map(|_| ())));
    assert!(names_worker(&created.map(|_| ())));
    assert!(names_worker(&unclaimed.map(|_| ())));

    Ok(())
}

#[tokio::test]
async fn a_worker_with_old_claims_in_one_project_is_answered_the_task_of_another() -> TestResult {
    // Arrange: `studio` left a claim in the harness's project, which has a
    // ready task, as has a project after it by key.
    let harness = Harness::new().await?;
    let account = octocat().github_id;
    list(&harness, &[WIDGETS]).await?;
    let other = project(&harness, "zebra", &[WIDGETS]).await?;
    harness
        .service
        .report_worker(account, report("studio", "home"))
        .await?;
    file(
        &harness,
        &harness.project,
        TaskRequest {
            repository: Some(WIDGETS.to_owned()),
            ..held("Left behind", "studio")
        },
    )
    .await?;
    file(&harness, &harness.project, task("Ready", Some(WIDGETS))).await?;
    let elsewhere = file(&harness, &other, task("Elsewhere", Some(WIDGETS))).await?;
    harness
        .clock
        .advance(STALE_AFTER_MS + 1 + UNSETTLED_CLAIM_MS);

    // Act
    let left = harness
        .service
        .report_worker(account, report("studio", "home"))
        .await?;
    let laptop = harness
        .service
        .report_worker(account, report("laptop", "home"))
        .await?;

    // Assert
    assert_eq!(taken(&left.next), Some(("zebra", elsewhere)));
    assert_eq!(
        taken(&laptop.next),
        Some((harness.project.project.key.as_str(), 2)),
        "another worker's claims do not count"
    );

    Ok(())
}
