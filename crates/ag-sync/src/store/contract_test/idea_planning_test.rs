//! The planner's reads and writes of a project's ideas: the idea it takes,
//! the proposal or failure it stores, the project it checks a proposal
//! against, and the event each ending appends.

use std::collections::BTreeMap;

use ag_sync_types::checkpoint::OpenGraph;
use ag_sync_types::dependency::{Edge, Status};
use ag_sync_types::idea::{Idea, IdeaState};
use ag_sync_types::limit::IDEA_FAILURE_MAX_CHARS;
use ag_sync_types::model::{EventKind, MilestoneStatus, TaskKind};
use ag_sync_types::proposal::{Proposal, ProposedMilestone, ProposedTask, Snapshot};
use futures_util::future::join_all;

use super::support_test::{
    LISTED, OWNER, STRANGER, TestResult, cancellation, close_as, key, new_milestone, new_task,
    owned, project, seed_project,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::idea::IdeaId;
use crate::domain::project::ProjectAccess;
use crate::domain::refusal::{Refusal, SyncError};
use crate::service::test_support::{PROJECT_KEY, octocat};
use crate::store::{NewTask, Recovered, Seed, Store};

/// Milliseconds in a UTC day.
const DAY_MS: u64 = 86_400_000;

/// The first millisecond of the UTC day the scenarios start on.
const DAY: u64 = 20_000 * DAY_MS;

/// Simultaneous takers of each race.
const RACERS: usize = 8;

/// What a scenario reads of an event of an idea: its kind, body, actor,
/// session, task, and milestone.
type Logged = (
    EventKind,
    Option<String>,
    String,
    Option<String>,
    Option<u64>,
    Option<u64>,
);

/// Returns the identifier of the idea numbered `number`.
fn id(number: u64) -> TestResult<IdeaId> {
    IdeaId::parse(&format!("idea_{number:024x}"))
        .ok_or_else(|| SyncError::Internal("not an idea identifier".into()))
}

/// Creates the project `other` of the owner.
async fn other(store: &dyn Store) -> TestResult<ProjectAccess> {
    store
        .create_project(project("other")?, Seed::default())
        .await?;

    owned("other", OWNER)
}

/// Returns `octocat`'s idea `number` of the project `access` at `at_ms`.
async fn submit(
    store: &dyn Store,
    access: &ProjectAccess,
    number: u64,
    at_ms: u64,
) -> TestResult<Idea> {
    store
        .submit_idea(
            access,
            &id(number)?,
            &format!("Idea {number}"),
            &octocat(),
            at_ms,
        )
        .await
}

/// Returns the events of ideas that the project's log holds after `after`.
async fn logged(store: &dyn Store, access: &ProjectAccess, after: u64) -> TestResult<Vec<Logged>> {
    Ok(store
        .changes(access, after, 500)
        .await?
        .events
        .into_iter()
        .map(|event| {
            (
                event.kind,
                event.body,
                event.actor,
                event.session,
                event.task,
                event.milestone,
            )
        })
        .collect())
}

/// Returns the latest `seq` of the project's log.
async fn latest(store: &dyn Store, access: &ProjectAccess) -> TestResult<u64> {
    Ok(store.changes(access, 0, 1).await?.latest_seq)
}

/// Returns what a proposal for an idea holds.
fn proposal() -> Proposal {
    Proposal {
        milestone: ProposedMilestone::Existing(1),
        questions: vec!["Which repository?".to_owned()],
        tasks: vec![ProposedTask {
            acceptance_criteria: vec!["Search works".to_owned()],
            brief: "Add it".to_owned(),
            depends_on: Vec::new(),
            depends_on_new: Vec::new(),
            human_input: None,
            kind: TaskKind::Task,
            links: Vec::new(),
            repository: None,
            title: "Add search".to_owned(),
        }],
    }
}

/// Returns whether `outcome` is the refusal `refusal`.
fn refused<Value>(outcome: &Result<Value, SyncError>, refusal: &Refusal) -> bool {
    matches!(outcome, Err(SyncError::Refused(found)) if found == refusal)
}

pub(crate) async fn the_planner_takes_the_oldest_submitted_idea_of_any_project_once(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    let access = key()?;
    let elsewhere = other(store).await?;
    submit(store, &access, 1, DAY + 30).await?;
    submit(store, &elsewhere, 2, DAY + 10).await?;
    submit(store, &access, 4, DAY + 10).await?;
    submit(store, &access, 3, DAY + 10).await?;
    let before = latest(store, &access).await?;

    // Act
    let mut taken = Vec::new();
    for _ in 0..5 {
        taken.push(store.take_idea(DAY + 100).await?);
    }
    let read = store.idea(&access, &id(3)?).await?;
    let after = latest(store, &access).await?;

    // Assert
    let order: Vec<Option<(String, String, IdeaState)>> = taken
        .iter()
        .map(|taken| {
            taken.as_ref().map(|taken| {
                (
                    taken.project.key.as_str().to_owned(),
                    taken.idea.id.clone(),
                    taken.idea.state,
                )
            })
        })
        .collect();
    let planning = |project: &str, number: u64| -> TestResult<_> {
        Ok(Some((
            project.to_owned(),
            id(number)?.as_str().to_owned(),
            IdeaState::Planning,
        )))
    };
    assert_eq!(
        order,
        [
            planning("acme", 3)?,
            planning("acme", 4)?,
            planning("other", 2)?,
            planning("acme", 1)?,
            None
        ],
        "oldest first, then by project key, then by identifier"
    );
    assert_eq!(
        taken
            .first()
            .and_then(Option::as_ref)
            .map(|taken| taken.project.owner),
        Some(OWNER)
    );
    assert_eq!(read.state, IdeaState::Planning);
    assert_eq!(after, before, "taking an idea appends no event");

    Ok(())
}

pub(crate) async fn a_planning_idea_is_proposed_or_failed_and_each_is_an_event(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    let access = key()?;
    for number in 1..=3 {
        submit(store, &access, number, DAY + number).await?;
    }
    for _ in 0..3 {
        store.take_idea(DAY + 60).await?;
    }
    let before = latest(store, &access).await?;

    // Act
    let proposed = store
        .propose_idea(&access, &id(1)?, DAY + 60, &proposal(), DAY + 70)
        .await?;
    let failed = store
        .fail_idea(
            &access,
            &id(2)?,
            DAY + 60,
            "  Spent\u{200b} the whole\nbudget  ",
            DAY + 73,
        )
        .await?;
    let cut = store
        .fail_idea(
            &access,
            &id(3)?,
            DAY + 60,
            &"x".repeat(IDEA_FAILURE_MAX_CHARS + 50),
            DAY + 74,
        )
        .await?;
    let first = store.idea(&access, &id(1)?).await?;
    let second = store.idea(&access, &id(2)?).await?;
    let third = store.idea(&access, &id(3)?).await?;
    let log = logged(store, &access, before).await?;

    // Assert
    assert!(proposed && failed && cut);
    assert_eq!(first.state, IdeaState::Proposed);
    assert_eq!(first.proposal, Some(proposal()));
    assert_eq!(first.failure, None);
    assert_eq!(second.state, IdeaState::Failed);
    assert_eq!(second.failure.as_deref(), Some("Spent the whole budget"));
    assert_eq!(second.proposal, None);
    assert_eq!(
        third.failure,
        Some("x".repeat(IDEA_FAILURE_MAX_CHARS)),
        "a reason is cut to its limit"
    );
    let planner = |kind, number: u64| -> TestResult<Logged> {
        Ok((
            kind,
            Some(id(number)?.as_str().to_owned()),
            "octocat".to_owned(),
            Some("planner".to_owned()),
            None,
            None,
        ))
    };
    assert_eq!(
        log,
        [
            planner(EventKind::IdeaProposed, 1)?,
            planner(EventKind::IdeaFailed, 2)?,
            planner(EventKind::IdeaFailed, 3)?,
        ],
        "each ending appends one event by the submitter"
    );

    Ok(())
}

pub(crate) async fn an_idea_that_is_not_planning_or_not_there_is_not_ended_and_nothing_is_appended(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    let access = key()?;
    for number in 1..=3 {
        submit(store, &access, number, DAY + number).await?;
    }
    let stranger = ProjectAccess {
        member: STRANGER,
        project: access.project.clone(),
    };
    let before = latest(store, &access).await?;

    // Act
    let submitted = (
        store
            .propose_idea(&access, &id(1)?, DAY + 50, &proposal(), DAY + 50)
            .await?,
        store
            .fail_idea(&access, &id(1)?, DAY + 50, "Too early", DAY + 50)
            .await?,
    );
    for _ in 0..3 {
        store.take_idea(DAY + 60).await?;
    }
    store
        .propose_idea(&access, &id(1)?, DAY + 60, &proposal(), DAY + 70)
        .await?;
    store
        .fail_idea(&access, &id(2)?, DAY + 60, "No budget left", DAY + 71)
        .await?;
    let after_ending = latest(store, &access).await?;
    let ended = (
        store
            .propose_idea(&access, &id(1)?, DAY + 60, &proposal(), DAY + 72)
            .await?,
        store
            .fail_idea(&access, &id(1)?, DAY + 60, "Late", DAY + 72)
            .await?,
        store
            .propose_idea(&access, &id(2)?, DAY + 60, &proposal(), DAY + 73)
            .await?,
        store
            .fail_idea(&access, &id(2)?, DAY + 60, "Again", DAY + 73)
            .await?,
    );
    let missing = (
        store
            .propose_idea(&access, &id(9)?, DAY + 60, &proposal(), DAY + 76)
            .await?,
        store
            .fail_idea(&access, &id(9)?, DAY + 60, "Gone", DAY + 76)
            .await?,
    );
    let strangers = (
        store
            .propose_idea(&stranger, &id(3)?, DAY + 60, &proposal(), DAY + 80)
            .await,
        store
            .fail_idea(&stranger, &id(3)?, DAY + 60, "No", DAY + 80)
            .await,
    );
    let after = latest(store, &access).await?;
    let failure = store.idea(&access, &id(2)?).await?.failure;
    let waiting = store.idea(&access, &id(3)?).await?.state;

    // Assert
    assert_eq!(
        submitted,
        (false, false),
        "a submitted idea is neither proposed nor failed"
    );
    assert_eq!(after_ending, before + 2);
    assert_eq!(ended, (false, false, false, false), "an ending is final");
    assert_eq!(missing, (false, false));
    assert!(
        refused(&strangers.0, &Refusal::ProjectNotFound),
        "{:?}",
        strangers.0
    );
    assert!(
        refused(&strangers.1, &Refusal::ProjectNotFound),
        "{:?}",
        strangers.1
    );
    assert_eq!(after, after_ending, "a refused ending appends no event");
    assert_eq!(failure.as_deref(), Some("No budget left"));
    assert_eq!(waiting, IdeaState::Planning);

    Ok(())
}

pub(crate) async fn simultaneous_takers_take_each_idea_once(store: &dyn Store) -> TestResult {
    // Arrange
    seed_project(store).await?;
    let access = key()?;
    let elsewhere = other(store).await?;
    submit(store, &access, 1, DAY + 1).await?;
    submit(store, &elsewhere, 2, DAY + 2).await?;
    submit(store, &access, 3, DAY + 3).await?;

    // Act
    let outcomes = join_all((0..RACERS).map(|_| store.take_idea(DAY + 10))).await;

    // Assert
    let mut taken: Vec<String> = Vec::new();
    for outcome in outcomes {
        if let Some(found) = outcome? {
            taken.push(found.idea.id);
        }
    }
    taken.sort();
    assert_eq!(
        taken,
        [
            id(1)?.as_str().to_owned(),
            id(2)?.as_str().to_owned(),
            id(3)?.as_str().to_owned(),
        ]
    );
    assert!(store.take_idea(DAY + 20).await?.is_none());

    Ok(())
}

/// Returns the new task titled `title`, which names the one repository the
/// project lists.
fn listed(title: &str) -> TestResult<NewTask> {
    Ok(NewTask {
        repository: Some(LISTED.to_owned()),
        ..new_task(title)?
    })
}

pub(crate) async fn a_snapshot_reads_what_a_proposal_is_checked_against(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    store
        .create_project(
            crate::domain::project::Project {
                repositories: vec![LISTED.to_owned()],
                ..project(PROJECT_KEY)?
            },
            Seed::default(),
        )
        .await?;
    let access = key()?;
    store
        .create_milestone(&access, new_milestone("Ship")?)
        .await?;
    store
        .create_milestone(&access, new_milestone("Later")?)
        .await?;
    store
        .create_milestone(&access, new_milestone("Dropped")?)
        .await?;
    close_as(store, 3, MilestoneStatus::Canceled, TEST_NOW_MS).await?;
    store.create_task(&access, listed("One")?).await?;
    store
        .create_task(
            &access,
            NewTask {
                depends_on: vec![1],
                ..listed("Two")?
            },
        )
        .await?;
    store.create_task(&access, listed("Three")?).await?;
    store
        .cancel_task(
            &access,
            3,
            &cancellation(),
            &crate::store::contract::support_test::admin(),
            TEST_NOW_MS,
        )
        .await?;
    let stranger = ProjectAccess {
        member: STRANGER,
        project: access.project.clone(),
    };

    // Act
    let snapshot = store.proposal_snapshot(&access).await?;
    let strangers = store.proposal_snapshot(&stranger).await;

    // Assert
    assert_eq!(
        snapshot,
        Snapshot {
            graph: OpenGraph {
                edges: vec![Edge {
                    depends_on: 1,
                    task: 2,
                }],
                tasks: [1, 2].into(),
            },
            milestones: BTreeMap::from([
                (1, MilestoneStatus::Open),
                (2, MilestoneStatus::Open),
                (3, MilestoneStatus::Canceled),
            ]),
            next_milestone: 4,
            next_task: 4,
            repositories: vec![LISTED.to_owned()],
            tasks: BTreeMap::from([(1, Status::Open), (2, Status::Open), (3, Status::Canceled),]),
        }
    );
    assert!(
        refused(&strangers, &Refusal::ProjectNotFound),
        "{strangers:?}"
    );

    Ok(())
}

/// The lease the recovery scenarios use.
const LEASE: u64 = 1_000;

/// Takes every submitted idea at `at_ms`.
async fn take_all(store: &dyn Store, at_ms: u64) -> TestResult {
    while store.take_idea(at_ms).await?.is_some() {}

    Ok(())
}

pub(crate) async fn a_run_a_recovery_ended_cannot_end_the_run_that_replaced_it(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    let access = key()?;
    submit(store, &access, 1, DAY + 1).await?;
    take_all(store, DAY + 10).await?;
    store.recover_ideas(DAY + 10 + LEASE, LEASE).await?;
    let second_run = DAY + 10 + LEASE + 1;
    store.take_idea(second_run).await?;
    let before = latest(store, &access).await?;

    // Act
    let late_proposal = store
        .propose_idea(&access, &id(1)?, DAY + 10, &proposal(), second_run + 5)
        .await?;
    let late_failure = store
        .fail_idea(&access, &id(1)?, DAY + 10, "Late", second_run + 5)
        .await?;
    let during = store.idea(&access, &id(1)?).await?.state;
    let appended = latest(store, &access).await?;
    let proposed = store
        .propose_idea(&access, &id(1)?, second_run, &proposal(), second_run + 6)
        .await?;

    // Assert
    assert!(!late_proposal, "the first run no longer holds the idea");
    assert!(!late_failure, "the first run no longer holds the idea");
    assert_eq!(during, IdeaState::Planning);
    assert_eq!(appended, before, "a late run appends nothing");
    assert!(proposed, "the run that holds the idea ends it");

    Ok(())
}

pub(crate) async fn a_run_that_started_before_its_idea_was_submitted_ends_it(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    let access = key()?;
    submit(store, &access, 1, DAY + 20).await?;
    submit(store, &access, 2, DAY + 30).await?;
    let run = DAY + 10;
    take_all(store, run).await?;

    // Act
    let proposed = store
        .propose_idea(&access, &id(1)?, run, &proposal(), DAY + 40)
        .await?;
    let failed = store
        .fail_idea(&access, &id(2)?, run, "Spent", DAY + 41)
        .await?;
    let first = store.idea(&access, &id(1)?).await?.state;
    let second = store.idea(&access, &id(2)?).await?.state;

    // Assert
    assert!(proposed, "the run that took the idea proposes it");
    assert!(failed, "the run that took the idea fails it");
    assert_eq!(first, IdeaState::Proposed);
    assert_eq!(second, IdeaState::Failed);

    Ok(())
}

pub(crate) async fn an_idea_a_stopped_run_left_planning_waits_again_and_is_taken_again(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    let access = key()?;
    submit(store, &access, 1, DAY + 1).await?;
    take_all(store, DAY + 10).await?;
    let before = latest(store, &access).await?;

    // Act
    let held = store.recover_ideas(DAY + 10 + LEASE - 1, LEASE).await?;
    let during = store.idea(&access, &id(1)?).await?.state;
    let lapsed = store.recover_ideas(DAY + 10 + LEASE, LEASE).await?;
    let after = store.idea(&access, &id(1)?).await?;
    let appended = latest(store, &access).await?;
    let again = store.take_idea(DAY + 10 + LEASE + 1).await?;

    // Assert
    assert_eq!(
        held,
        Recovered {
            failed: 0,
            next_ms: Some(DAY + 10 + LEASE),
            requeued: 0
        },
        "a run within its lease holds the idea, and the lease's end is answered"
    );
    assert_eq!(during, IdeaState::Planning);
    assert_eq!(
        lapsed,
        Recovered {
            failed: 0,
            next_ms: None,
            requeued: 1
        }
    );
    assert_eq!(after.state, IdeaState::Submitted);
    assert_eq!(after.failure, None);
    assert_eq!(appended, before, "requeueing appends no event");
    assert_eq!(
        again.map(|taken| (taken.idea.id, taken.idea.state)),
        Some((id(1)?.as_str().to_owned(), IdeaState::Planning))
    );

    Ok(())
}

pub(crate) async fn an_idea_whose_runs_are_spent_is_failed_by_recovery_and_not_taken_again(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    let access = key()?;
    submit(store, &access, 1, DAY + 1).await?;
    let before = latest(store, &access).await?;
    let mut now = DAY + 10;
    let mut recoveries = Vec::new();
    for _ in 0..3 {
        take_all(store, now).await?;
        now += LEASE;
        recoveries.push(store.recover_ideas(now, LEASE).await?);
        now += 1;
    }

    // Act
    let after = store.idea(&access, &id(1)?).await?;
    let log = logged(store, &access, before).await?;
    let taken = store.take_idea(now).await?;

    // Assert
    let totals: Vec<(u64, u64)> = recoveries
        .iter()
        .map(|recovered| (recovered.requeued, recovered.failed))
        .collect();
    assert_eq!(totals, [(1, 0), (1, 0), (0, 1)]);
    assert_eq!(after.state, IdeaState::Failed);
    assert_eq!(
        after.failure.as_deref(),
        Some("The planner run was interrupted 3 times")
    );
    assert_eq!(
        log,
        [(
            EventKind::IdeaFailed,
            Some(id(1)?.as_str().to_owned()),
            "octocat".to_owned(),
            Some("planner".to_owned()),
            None,
            None,
        )]
    );
    assert!(taken.is_none(), "a failed idea is not taken again");

    Ok(())
}

pub(crate) async fn recovery_requeues_the_ideas_of_every_project_and_leaves_the_rest_alone(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    let access = key()?;
    let elsewhere = other(store).await?;
    for number in 1..=4 {
        submit(store, &access, number, DAY + number).await?;
    }
    submit(store, &elsewhere, 5, DAY + 5).await?;
    take_all(store, DAY + 10).await?;
    store
        .propose_idea(&access, &id(1)?, DAY + 10, &proposal(), DAY + 20)
        .await?;
    store
        .fail_idea(&access, &id(2)?, DAY + 10, "No budget left", DAY + 20)
        .await?;
    submit(store, &access, 6, DAY + 30).await?;
    let before = latest(store, &access).await?;

    // Act
    let recovered = store.recover_ideas(DAY + 10 + LEASE, LEASE).await?;
    let states = [
        store.idea(&access, &id(1)?).await?.state,
        store.idea(&access, &id(2)?).await?.state,
        store.idea(&access, &id(3)?).await?.state,
        store.idea(&access, &id(4)?).await?.state,
        store.idea(&elsewhere, &id(5)?).await?.state,
        store.idea(&access, &id(6)?).await?.state,
    ];
    let after = latest(store, &access).await?;
    let nothing = store.recover_ideas(DAY + 10 + LEASE, LEASE).await?;

    // Assert
    assert_eq!(
        recovered,
        Recovered {
            failed: 0,
            next_ms: None,
            requeued: 3
        },
        "the ideas of every project that no run holds are recovered"
    );
    assert_eq!(
        states,
        [
            IdeaState::Proposed,
            IdeaState::Failed,
            IdeaState::Submitted,
            IdeaState::Submitted,
            IdeaState::Submitted,
            IdeaState::Submitted,
        ]
    );
    assert_eq!(after, before);
    assert_eq!(
        nothing,
        Recovered::default(),
        "recovery finds nothing the second time"
    );

    Ok(())
}

pub(crate) async fn a_run_within_its_lease_keeps_its_idea_while_an_older_run_is_recovered(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    let access = key()?;
    submit(store, &access, 1, DAY + 1).await?;
    submit(store, &access, 2, DAY + 2).await?;
    let first = store.take_idea(DAY + 10).await?;
    let second = store.take_idea(DAY + 400).await?;

    // Act
    let recovered = store.recover_ideas(DAY + 10 + LEASE, LEASE).await?;
    let held = store.idea(&access, &id(2)?).await?.state;
    let requeued = store.idea(&access, &id(1)?).await?.state;

    // Assert
    assert!(first.is_some() && second.is_some());
    assert_eq!(
        recovered,
        Recovered {
            failed: 0,
            next_ms: Some(DAY + 400 + LEASE),
            requeued: 1
        },
        "the lease of the run that still holds an idea is answered"
    );
    assert_eq!(
        held,
        IdeaState::Planning,
        "a run within its lease is not taken over"
    );
    assert_eq!(requeued, IdeaState::Submitted);

    Ok(())
}

pub(crate) async fn simultaneous_recoverers_recover_each_idea_once(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    let access = key()?;
    let elsewhere = other(store).await?;
    submit(store, &access, 1, DAY + 1).await?;
    submit(store, &elsewhere, 2, DAY + 2).await?;
    submit(store, &access, 3, DAY + 3).await?;
    take_all(store, DAY + 10).await?;

    // Act
    let outcomes =
        join_all((0..RACERS).map(|_| store.recover_ideas(DAY + 10 + LEASE, LEASE))).await;

    // Assert
    let mut requeued = 0;
    for outcome in outcomes {
        requeued += outcome?.requeued;
    }
    assert_eq!(requeued, 3);

    Ok(())
}
