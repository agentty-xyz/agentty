//! Starting work: the project a start names, and the task it claims,
//! takes over, or creates; and activity reports.

use ag_sync_types::human_input::Topic;
use ag_sync_types::model::{EventKind, TaskLink, TaskState};

use super::support_test::{
    OWNER, RELAY_GOAL, STRANGER, TestResult, admin, at, cancellation, claim, create_tasks, key,
    new_task_in, owned, project, seed, seed_repository, start, starting,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::milestone::MilestoneDraft;
use crate::domain::project::ProjectAccess;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, TaskStatus};
use crate::service::test_support::{PROJECT_KEY, STALE_AFTER_MS, hubot, octocat};
use crate::store::{NewMilestone, Seed, Store};

pub(crate) async fn a_start_creates_its_task_once_a_milestone_fits_it(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    let recorded = project(PROJECT_KEY)?;
    store
        .create_project(recorded.clone(), Seed::default())
        .await?;
    let first = start(&octocat(), "clm_1", "Fix the oven reconnect", at(0))?;
    let again = start(&octocat(), "clm_2", "Fix the oven reconnect", at(5))?;
    let other = start(&octocat(), "clm_3", "Speed up the recipe view", at(5))?;

    // Act: the project has no milestone yet; once one is close enough,
    // starts create their tasks under it.
    let refused = store.start_work(&key()?, first).await;
    let before = store.changes(&key()?, 0, 10).await?;
    store
        .create_milestone(
            &key()?,
            NewMilestone {
                at_ms: TEST_NOW_MS,
                creator: octocat(),
                depends_on: Vec::new(),
                draft: MilestoneDraft::new("Ship", RELAY_GOAL)?,
                placement: None,
            },
        )
        .await?;
    let started = store.start_work(&key()?, again).await?;
    let second = store.start_work(&key()?, other).await?;
    let listed = store.list_projects(OWNER, at(5)).await?;
    let changes = store.changes(&key()?, 0, 10).await?;

    // Assert
    assert!(
        matches!(
            &refused,
            Err(SyncError::Refused(Refusal::MilestoneRequired { project }))
                if project == "acme"
        ),
        "{refused:?}"
    );
    assert_eq!(before.latest_seq, 0, "the refused start created no task");
    assert!(started.created);
    assert_eq!(started.project, recorded, "the project the start locked");
    assert_eq!(started.entry.task.number, 1);
    assert_eq!(started.entry.task.title, "Fix the oven reconnect");
    assert_eq!(started.entry.task.brief, "Brief of Fix the oven reconnect");
    assert_eq!(started.entry.task.created_by, "octocat");
    assert_eq!(started.entry.task.milestone, 1);
    assert_eq!(started.milestone.number, 1);
    assert_eq!(
        started.entry.hold.as_ref().map(|hold| &hold.account),
        Some(&octocat())
    );
    assert_eq!(started.open, std::slice::from_ref(&started.entry));
    assert!(second.created);
    assert_eq!(second.project, recorded);
    assert_eq!(second.entry.task.number, 2);
    let open: Vec<u64> = second.open.iter().map(|entry| entry.task.number).collect();
    assert_eq!(open, [1, 2]);
    assert_eq!(listed.len(), 1, "a start creates no project");
    assert_eq!(listed[0].counts.in_progress, 2);
    let kinds: Vec<(Option<u64>, EventKind, Option<&str>)> = changes
        .events
        .iter()
        .map(|event| (event.task, event.kind, event.session.as_deref()))
        .collect();
    assert_eq!(
        kinds,
        [
            (None, EventKind::MilestoneCreated, None),
            (Some(1), EventKind::TaskCreated, Some("studio")),
            (Some(1), EventKind::TaskClaimed, Some("studio")),
            (Some(2), EventKind::TaskCreated, Some("studio")),
            (Some(2), EventKind::TaskClaimed, Some("studio")),
        ]
    );

    Ok(())
}

/// A start names its project as the asking account: another account's
/// project, or a key nobody uses, is not found, and the start changes
/// nothing.
pub(crate) async fn a_start_finds_no_project_the_account_is_not_a_member_of(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_repository(store, RELAY_GOAL).await?;
    let theirs = ProjectAccess {
        member: STRANGER,
        project: key()?.project,
    };
    let nowhere = owned("nowhere", STRANGER)?;
    let work = || start(&hubot(), "clm_1", "Fix the oven reconnect", at(0));

    // Act
    let refused = store.start_work(&theirs, work()?).await;
    let unknown = store.start_work(&nowhere, work()?).await;
    let changes = store.changes(&key()?, 0, 10).await?;
    let listed = store.list_projects(STRANGER, at(0)).await?;

    // Assert
    for outcome in [refused, unknown] {
        assert!(
            matches!(outcome, Err(SyncError::Refused(Refusal::ProjectNotFound))),
            "{outcome:?}"
        );
    }
    assert_eq!(changes.latest_seq, 1, "only the milestone's event");
    assert_eq!(listed, Vec::new(), "a start creates no project");

    Ok(())
}

pub(crate) async fn a_start_with_no_close_open_milestone_is_refused_and_creates_nothing(
    store: &dyn Store,
) -> TestResult {
    // Arrange: M1 is open but unrelated, and M2, which is close, is done.
    seed_repository(store, "Unrelated words entirely.").await?;
    store
        .create_milestone(
            &key()?,
            NewMilestone {
                at_ms: TEST_NOW_MS,
                creator: octocat(),
                depends_on: Vec::new(),
                draft: MilestoneDraft::new("Oven", RELAY_GOAL)?,
                placement: None,
            },
        )
        .await?;
    store
        .close_milestone(
            &key()?,
            2,
            (ag_sync_types::model::MilestoneStatus::Done, None),
            &admin(),
            TEST_NOW_MS,
        )
        .await?;
    let before = store.changes(&key()?, 0, 10).await?;
    let work = start(&octocat(), "clm_1", "Fix the oven reconnect", at(5))?;

    // Act
    let refused = store.start_work(&key()?, work).await;
    let after = store.changes(&key()?, 0, 10).await?;
    let listed = store.list_projects(OWNER, at(5)).await?;

    // Assert
    assert!(
        matches!(
            &refused,
            Err(SyncError::Refused(Refusal::MilestoneRequired { project }))
                if project == "acme"
        ),
        "{refused:?}"
    );
    assert_eq!(after, before);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].counts.total(), 0, "no task was created");

    Ok(())
}

pub(crate) async fn a_start_claims_the_open_task_that_says_the_same_thing(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_repository(store, RELAY_GOAL).await?;
    create_tasks(
        store,
        &["Fix the oven reconnect", "Speed up the recipe view"],
    )
    .await?;
    store
        .claim_task(&key()?, 2, claim(hubot(), "clm_h", at(0), false)?)
        .await?;
    let work = start(&octocat(), "clm_1", "Fix oven reconnect", at(5))?;

    // Act
    let started = store.start_work(&key()?, work).await?;
    let changes = store.changes(&key()?, 4, 10).await?;

    // Assert
    assert!(!started.created);
    assert_eq!(started.entry.task.number, 1);
    assert_eq!(started.entry.state(at(5)), TaskState::InProgress);
    let open: Vec<u64> = started.open.iter().map(|entry| entry.task.number).collect();
    assert_eq!(open, [1, 2]);
    let kinds: Vec<(Option<u64>, EventKind)> = changes
        .events
        .iter()
        .map(|event| (event.task, event.kind))
        .collect();
    assert_eq!(kinds, [(Some(1), EventKind::TaskClaimed)]);

    Ok(())
}

pub(crate) async fn a_start_is_refused_while_another_session_holds_the_work(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_repository(store, RELAY_GOAL).await?;
    create_tasks(store, &["Fix the oven reconnect"]).await?;
    store
        .claim_task(&key()?, 1, claim(hubot(), "clm_h", at(0), false)?)
        .await?;
    let title = "Fix the oven reconnect";
    let same = start(&octocat(), "clm_1", title, at(5))?;
    let takeover = starting(&octocat(), "clm_2", title, at(5), |request| {
        request.takeover = Some(1);
    })?;
    let separate = starting(&octocat(), "clm_3", title, at(5), |request| {
        request.not_duplicates = vec![1];
    })?;

    // Act
    let refused = store.start_work(&key()?, same).await;
    let refused_takeover = store.start_work(&key()?, takeover).await;
    let before = store.changes(&key()?, 0, 10).await?;
    let created = store.start_work(&key()?, separate).await?;

    // Assert
    for refusal in [refused, refused_takeover] {
        assert!(
            matches!(
                &refusal,
                Err(SyncError::Refused(Refusal::TaskInProgress { project, task, .. }))
                    if project == "acme"
                        && task.number == 1
                        && task.holder.as_ref().map(|holder| holder.github_login.as_str())
                            == Some("hubot")
            ),
            "{refusal:?}"
        );
    }
    assert_eq!(before.latest_seq, 3);
    assert!(created.created);
    assert_eq!(created.entry.task.number, 2);
    assert_eq!(created.entry.task.milestone, 1);

    Ok(())
}

pub(crate) async fn a_takeover_follows_the_claim_rules(store: &dyn Store) -> TestResult {
    // Arrange
    seed_repository(store, RELAY_GOAL).await?;
    create_tasks(store, &["Stale work", "Own work", "Done work"]).await?;
    store
        .claim_task(&key()?, 1, claim(hubot(), "clm_h", at(0), false)?)
        .await?;
    store
        .claim_task(&key()?, 2, claim(octocat(), "clm_o", at(0), false)?)
        .await?;
    store
        .claim_task(&key()?, 3, claim(octocat(), "clm_d", at(0), false)?)
        .await?;
    store
        .finish_task(
            &key()?,
            3,
            SecretHash::of("clm_d"),
            &octocat(),
            Finish::new("Done", None)?,
            TEST_NOW_MS,
        )
        .await?;
    let later = at(STALE_AFTER_MS + 1);
    let taking = |claim_id: &str, number: u64| {
        starting(&octocat(), claim_id, "Unrelated title", later, |request| {
            request.takeover = Some(number);
        })
    };

    // Act
    let seq = store.changes(&key()?, 0, 20).await?.latest_seq;
    let undecided = store.start_work(&key()?, taking("clm_0", 1)?).await;
    let after_refusal = store.changes(&key()?, 0, 20).await?.latest_seq;
    store
        .set_decision(
            &key()?,
            (Topic::Takeover, "Agents may take over"),
            &octocat(),
            5,
        )
        .await?;
    let stale = store.start_work(&key()?, taking("clm_1", 1)?).await?;
    let own = store.start_work(&key()?, taking("clm_2", 2)?).await?;
    let closed = store.start_work(&key()?, taking("clm_3", 3)?).await;
    let missing = store.start_work(&key()?, taking("clm_4", 9)?).await;
    let changes = store.changes(&key()?, 0, 20).await?;

    // Assert
    assert!(matches!(
        undecided,
        Err(SyncError::Refused(Refusal::TaskHeld {
            number: 1,
            state: TaskState::Stale,
            takeover_refused: true,
            needs_decision: true,
            ..
        }))
    ));
    assert_eq!(after_refusal, seq, "a refusal appends nothing");
    assert!(!stale.created);
    assert_eq!(stale.entry.task.number, 1);
    assert_eq!(stale.entry.hold.map(|hold| hold.account), Some(octocat()));
    assert_eq!(own.entry.task.number, 2);
    assert!(matches!(
        closed,
        Err(SyncError::Refused(Refusal::TaskClosed {
            by_merge: false,
            number: 3,
            status: TaskStatus::Done
        }))
    ));
    assert!(
        matches!(
            &missing,
            Err(SyncError::Refused(Refusal::Invalid(message)))
                if message.starts_with("takeover names #9")
        ),
        "{missing:?}"
    );
    let last: Vec<(Option<u64>, EventKind)> = changes
        .events
        .iter()
        .rev()
        .take(2)
        .map(|event| (event.task, event.kind))
        .collect();
    assert_eq!(
        last,
        [
            (Some(2), EventKind::ClaimTakenOver),
            (Some(1), EventKind::ClaimTakenOver)
        ]
    );

    Ok(())
}

pub(crate) async fn an_activity_report_needs_the_live_claim_and_changes_nothing_else(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One", "Two"]).await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;
    store
        .cancel_task(&key()?, 2, &cancellation(), &octocat(), TEST_NOW_MS)
        .await?;
    let later = TEST_NOW_MS + STALE_AFTER_MS;

    // Act
    store
        .report_activity(&key()?, 1, SecretHash::of("clm_1"), later)
        .await?;
    let refusals = [
        store
            .report_activity(&key()?, 1, SecretHash::of("clm_x"), later)
            .await,
        store
            .report_activity(&key()?, 2, SecretHash::of("clm_1"), later)
            .await,
        store
            .report_activity(&key()?, 9, SecretHash::of("clm_1"), later)
            .await,
    ];
    let view = store.task(&key()?, 1, None).await?;

    // Assert
    let hold = view.entry.hold.clone();
    assert_eq!(
        hold.map(|hold| (hold.claimed_at_ms, hold.last_activity_at_ms)),
        Some((TEST_NOW_MS, later))
    );
    assert_eq!(
        view.entry.state(at(STALE_AFTER_MS + 2)),
        TaskState::InProgress
    );
    assert_eq!(view.entry.task.updated_at_ms, TEST_NOW_MS);
    assert_eq!(view.events.len(), 2);
    assert!(matches!(
        &refusals[0],
        Err(SyncError::Refused(Refusal::NotYourClaim { number: 1, .. }))
    ));
    assert!(matches!(
        &refusals[1],
        Err(SyncError::Refused(Refusal::TaskClosed { number: 2, .. }))
    ));
    assert!(matches!(
        &refusals[2],
        Err(SyncError::Refused(Refusal::TaskNotFound(9)))
    ));

    Ok(())
}

pub(crate) async fn a_start_files_a_new_task_under_the_closest_milestone(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    store
        .create_project(project("acme")?, Seed::default())
        .await?;
    for (title, goal) in [
        ("Oven reliability", "Reconnect the oven after a suspend."),
        ("Diff view", "Speed up the recipe view."),
        ("Closed oven work", "The oven reconnect after a suspend."),
    ] {
        store
            .create_milestone(
                &key()?,
                NewMilestone {
                    at_ms: TEST_NOW_MS,
                    creator: octocat(),
                    depends_on: Vec::new(),
                    draft: MilestoneDraft::new(title, goal)?,
                    placement: None,
                },
            )
            .await?;
    }
    store
        .close_milestone(
            &key()?,
            3,
            (ag_sync_types::model::MilestoneStatus::Done, None),
            &admin(),
            TEST_NOW_MS,
        )
        .await?;
    store
        .create_task(&key()?, new_task_in("Polish the diff colors", 2)?)
        .await?;
    store
        .claim_task(&key()?, 1, claim(hubot(), "clm_h", at(0), false)?)
        .await?;
    let filed = start(&octocat(), "clm_1", "Fix the oven reconnect", at(5))?;
    let unfiled = start(&octocat(), "clm_2", "Rename the settings page", at(5))?;
    let held = start(&octocat(), "clm_3", "Polish the diff colors", at(5))?;

    // Act
    let started = store.start_work(&key()?, filed).await?;
    let plain = store.start_work(&key()?, unfiled).await;
    let refused = store.start_work(&key()?, held).await;
    let changes = store.changes(&key()?, 0, 20).await?;

    // Assert
    assert!(started.created);
    assert_eq!(started.entry.task.milestone, 1);
    assert_eq!(started.milestone.title, "Oven reliability");
    assert!(
        matches!(
            &plain,
            Err(SyncError::Refused(Refusal::MilestoneRequired { project })) if project == "acme"
        ),
        "{plain:?}"
    );
    assert!(
        matches!(
            &refused,
            Err(SyncError::Refused(Refusal::TaskInProgress { milestone: found, task, .. }))
                if found.number == 2 && found.title == "Diff view" && task.milestone == 2
        ),
        "{refused:?}"
    );
    let created: Vec<Option<u64>> = changes
        .events
        .iter()
        .filter(|event| event.kind == EventKind::TaskCreated)
        .map(|event| event.task)
        .collect();
    assert_eq!(created, [Some(1), Some(2)]);
    assert!(changes.events.iter().any(|event| event.task == Some(2)
        && event.milestone == Some(1)
        && event.kind == EventKind::TaskCreated));

    Ok(())
}

pub(crate) async fn a_start_that_claims_a_filed_task_keeps_its_milestone(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    store
        .create_project(project("acme")?, Seed::default())
        .await?;
    store
        .create_milestone(
            &key()?,
            NewMilestone {
                at_ms: TEST_NOW_MS,
                creator: octocat(),
                depends_on: Vec::new(),
                draft: MilestoneDraft::new("Elsewhere", "Unrelated words entirely.")?,
                placement: None,
            },
        )
        .await?;
    store
        .create_task(&key()?, new_task_in("Fix the oven reconnect", 1)?)
        .await?;
    let work = start(&octocat(), "clm_1", "Fix the oven reconnect", at(5))?;

    // Act
    let started = store.start_work(&key()?, work).await?;

    // Assert
    assert!(!started.created);
    assert_eq!(started.entry.task.milestone, 1);
    assert_eq!(started.milestone.number, 1);

    Ok(())
}

pub(crate) async fn a_start_by_task_number_claims_explicitly_with_dependencies_and_links(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_repository(store, RELAY_GOAL).await?;
    create_tasks(store, &["Prereq task"]).await?;
    let links = vec![TaskLink {
        label: Some("Spec".to_owned()),
        target: "https://example.com/spec".to_owned(),
    }];
    let mut dependent = super::support_test::new_task("Dependent task")?;
    dependent.depends_on = vec![1];
    dependent.links.clone_from(&links);
    store.create_task(&key()?, dependent).await?;
    let explicit = starting(&octocat(), "clm_exp", "", at(5), |request| {
        request.brief.clear();
        request.task_number = Some(2);
    })?;

    // Act
    let started = store.start_work(&key()?, explicit).await?;

    // Assert
    assert!(!started.created);
    assert_eq!(started.entry.task.number, 2);
    assert_eq!(started.links, links);
    assert_eq!(started.dependencies.len(), 1);
    assert_eq!(started.dependencies[0].task.number, 1);

    Ok(())
}
