//! A project's roadmap: what each store reads for it, built by the shared
//! rules, adds up to the project's status.

use ag_sync_types::model::{DoneWork, Roadmap, RoadmapScope, TaskCounts, TaskKind};
use ag_sync_types::roadmap::{self, OpenRead, RoadmapLimits, RoadmapState};

use super::support_test::{
    STRANGER, TestResult, admin, at, cancellation, claim, key, new_milestone, new_task,
    new_task_in, owned, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::dependency::DependencyChange;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::roadmap::read_time;
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, KindChange};
use crate::service::test_support::{PROJECT_KEY, octocat};
use crate::store::{NewTask, StatusLimits, Store};

/// Makes task `number` depend on `add`.
async fn depend(store: &dyn Store, number: u64, add: &[u64]) -> TestResult {
    let change = DependencyChange {
        add: add.to_vec(),
        remove: Vec::new(),
    };
    store
        .change_task_dependencies(&key()?, number, change, &admin(), None, TEST_NOW_MS)
        .await?;

    Ok(())
}

/// Reads the roadmap of `scope` from `store`, with no done work, and builds
/// it.
async fn built(store: &dyn Store, scope: RoadmapScope) -> TestResult<Roadmap> {
    built_asking(store, scope, Some(DoneWork::Fold)).await
}

/// Reads the roadmap of `scope` from `store` as `done` asks and builds it.
async fn built_asking(
    store: &dyn Store,
    scope: RoadmapScope,
    done: Option<DoneWork>,
) -> TestResult<Roadmap> {
    let read = store
        .roadmap(&key()?, scope, done, RoadmapLimits::ANSWER, at(0))
        .await?;

    Ok(roadmap::build(
        read,
        scope,
        done,
        RoadmapLimits::ANSWER,
        read_time(at(0)),
    ))
}

/// Fills the seeded project: under M1, #1 depends on #5, which is done, and
/// #2, held, on #1; under M2, #3 depends on #2 and on #4, which is
/// canceled.
async fn plan(store: &dyn Store) -> TestResult {
    let project = key()?;
    store
        .create_milestone(&project, new_milestone("Later")?)
        .await?;
    for (title, milestone) in [
        ("One", 1),
        ("Two", 1),
        ("Three", 2),
        ("Four", 2),
        ("Five", 1),
    ] {
        store
            .create_task(&project, new_task_in(title, milestone)?)
            .await?;
    }
    depend(store, 1, &[5]).await?;
    depend(store, 2, &[1]).await?;
    depend(store, 3, &[2, 4]).await?;
    for number in [2, 5] {
        store
            .claim_task(
                &project,
                number,
                claim(octocat(), &format!("clm_{number}"), at(0), false)?,
            )
            .await?;
    }
    store
        .finish_task(
            &project,
            5,
            SecretHash::of("clm_5"),
            &octocat(),
            Finish::new("Done", None)?,
            TEST_NOW_MS,
        )
        .await?;
    store
        .cancel_task(&project, 4, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;

    Ok(())
}

pub(crate) async fn a_roadmap_reads_what_each_task_waits_on_and_adds_up_to_the_status(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    plan(store).await?;

    // Act
    let roadmap = built(store, RoadmapScope::All).await?;
    let status = store.status(&key()?, StatusLimits::ANSWER, at(0)).await?;

    // Assert
    let tasks: Vec<(u64, &str, Option<u64>)> = roadmap
        .tasks
        .iter()
        .map(|task| (task.number, task.state.as_str(), task.wave))
        .collect();
    assert_eq!(
        tasks,
        [
            (1, "ready", Some(0)),
            (2, "in_progress", Some(1)),
            (3, "blocked", Some(2)),
        ]
    );
    let unmet: Vec<(&[u64], &[u64])> = roadmap
        .tasks
        .iter()
        .map(|task| (task.waits_on.as_slice(), task.broken.as_slice()))
        .collect();
    assert_eq!(
        unmet,
        [
            (&[][..], &[][..]),
            (&[1][..], &[][..]),
            (&[2][..], &[4][..])
        ]
    );
    assert_eq!(roadmap.tasks[0].depends_on, [5]);
    assert_eq!(roadmap.tasks[0].title, "One");
    assert_eq!(
        roadmap.tasks[1]
            .holder
            .as_ref()
            .map(|holder| holder.github_login.as_str()),
        Some("octocat")
    );
    let lanes: Vec<(u64, &str, TaskCounts)> = roadmap
        .lanes
        .iter()
        .map(|lane| (lane.milestone, lane.title.as_str(), lane.states))
        .collect();
    assert_eq!(
        lanes,
        [
            (
                1,
                "Ship",
                TaskCounts {
                    closed: 1,
                    done: 1,
                    in_progress: 1,
                    unclaimed: 1,
                    ..TaskCounts::default()
                }
            ),
            (
                2,
                "Later",
                TaskCounts {
                    canceled: 1,
                    closed: 1,
                    unclaimed: 1,
                    ..TaskCounts::default()
                }
            ),
        ]
    );
    let counts = status.counts;
    assert_eq!(
        (
            roadmap.states.open(),
            roadmap.states.done,
            roadmap.states.canceled
        ),
        (
            counts.in_progress + counts.stale + counts.unclaimed,
            counts.done,
            counts.canceled
        ),
        "the roadmap adds up to the status"
    );
    let lanes_total: u64 = roadmap.lanes.iter().map(|lane| lane.states.total()).sum();
    assert_eq!(lanes_total, roadmap.states.total());
    assert_eq!(roadmap.waves, 3);
    assert_eq!(roadmap.project.key, PROJECT_KEY);

    Ok(())
}

pub(crate) async fn a_roadmap_scope_names_a_milestone_of_the_project(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    plan(store).await?;

    // Act
    let second = built(store, RoadmapScope::Milestone(2)).await?;
    let unknown = store
        .roadmap(
            &key()?,
            RoadmapScope::Milestone(9),
            None,
            RoadmapLimits::ANSWER,
            at(0),
        )
        .await;
    let another_account = store
        .roadmap(
            &owned(PROJECT_KEY, STRANGER)?,
            RoadmapScope::All,
            None,
            RoadmapLimits::ANSWER,
            at(0),
        )
        .await;

    // Assert
    let answered: Vec<(u64, bool)> = second
        .tasks
        .iter()
        .map(|task| (task.number, task.outside))
        .collect();
    assert_eq!(answered, [(2, true), (3, false)], "only what #3 waits on");
    assert_eq!(second.states.unclaimed, 1);
    assert_eq!(second.states.canceled, 1);
    assert!(
        matches!(
            unknown,
            Err(SyncError::Refused(Refusal::MilestoneNotFound(9)))
        ),
        "{unknown:?}"
    );
    assert!(
        matches!(
            another_account,
            Err(SyncError::Refused(Refusal::ProjectNotFound))
        ),
        "{another_account:?}"
    );

    Ok(())
}

pub(crate) async fn too_many_open_tasks_are_counted_without_dependencies(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    plan(store).await?;
    let limits = RoadmapLimits {
        open_tasks: 2,
        ..RoadmapLimits::ANSWER
    };

    // Act
    let read = store
        .roadmap(
            &key()?,
            RoadmapScope::All,
            Some(DoneWork::Show),
            limits,
            at(0),
        )
        .await?;
    let counted = matches!(read.open, OpenRead::Counted(_));
    let dependencies = read.dependencies.len();
    let done = read.done.len();
    let roadmap = roadmap::build(
        read,
        RoadmapScope::All,
        Some(DoneWork::Show),
        limits,
        read_time(at(0)),
    );

    // Assert
    assert!(counted, "three open tasks pass a limit of two");
    assert_eq!(dependencies, 0, "no dependency is read");
    assert_eq!(done, 0, "no done work is read, though it was asked for");
    assert!(!roadmap.done_shown);
    assert!(roadmap.overflow);
    assert_eq!(
        roadmap.states,
        TaskCounts {
            canceled: 1,
            closed: 2,
            done: 1,
            in_progress: 1,
            unclaimed: 2,
            ..TaskCounts::default()
        }
    );
    assert_eq!(roadmap.tasks, Vec::new());

    Ok(())
}

/// Finishes task `number`, held through `claim_id`, at `at_ms`.
async fn finish(store: &dyn Store, number: u64, at_ms: u64) -> TestResult {
    let claim_id = format!("clm_done_{number}");
    store
        .claim_task(&key()?, number, claim(octocat(), &claim_id, at(0), false)?)
        .await?;
    store
        .finish_task(
            &key()?,
            number,
            SecretHash::of(&claim_id),
            &octocat(),
            Finish::new("Done", None)?,
            at_ms,
        )
        .await?;

    Ok(())
}

pub(crate) async fn a_roadmap_answers_a_scopes_done_work_on_request_latest_first(
    store: &dyn Store,
) -> TestResult {
    // Arrange: under M1, #1, #2, and #3 are done and #5 is open, and #4 is
    // open under M2; #2 depends on #1, and #3 on both.
    seed(store).await?;
    let project = key()?;
    store
        .create_milestone(&project, new_milestone("Later")?)
        .await?;
    for title in ["One", "Two", "Three"] {
        store.create_task(&project, new_task(title)?).await?;
    }
    store.create_task(&project, new_task_in("Four", 2)?).await?;
    store.create_task(&project, new_task("Five")?).await?;
    depend(store, 2, &[1]).await?;
    depend(store, 3, &[1, 2]).await?;
    finish(store, 2, TEST_NOW_MS + 10).await?;
    finish(store, 1, TEST_NOW_MS + 30).await?;
    finish(store, 3, TEST_NOW_MS + 30).await?;
    let numbers =
        |roadmap: &Roadmap| -> Vec<u64> { roadmap.tasks.iter().map(|task| task.number).collect() };

    // Act
    let by_default = built_asking(store, RoadmapScope::All, None).await?;
    let folded = built_asking(store, RoadmapScope::All, Some(DoneWork::Fold)).await?;
    let shown_for_a_milestone =
        built_asking(store, RoadmapScope::Milestone(1), Some(DoneWork::Show)).await?;
    let later = built_asking(store, RoadmapScope::Milestone(2), None).await?;
    let narrow = RoadmapLimits {
        tasks: 2,
        ..RoadmapLimits::ANSWER
    };
    let narrow_read = store
        .roadmap(
            &key()?,
            RoadmapScope::All,
            Some(DoneWork::Show),
            narrow,
            at(0),
        )
        .await?;
    let folded_read = store
        .roadmap(
            &key()?,
            RoadmapScope::All,
            Some(DoneWork::Fold),
            RoadmapLimits::ANSWER,
            at(0),
        )
        .await?;
    let milestone_read = store
        .roadmap(
            &key()?,
            RoadmapScope::Milestone(1),
            None,
            RoadmapLimits::ANSWER,
            at(0),
        )
        .await?;

    // Assert
    assert!(by_default.done_shown, "five tasks are a small scope");
    assert_eq!(
        numbers(&by_default),
        [4, 5, 3, 1, 2],
        "the open tasks, then the done ones, the latest closed first and the higher number first \
         among those closed at once"
    );
    let done: Vec<(u64, Vec<u64>, Option<u64>, RoadmapState)> = by_default.tasks[2..]
        .iter()
        .map(|task| (task.number, task.depends_on.clone(), task.wave, task.state))
        .collect();
    assert_eq!(
        done,
        [
            (3, vec![1, 2], None, RoadmapState::Done),
            (1, Vec::new(), None, RoadmapState::Done),
            (2, vec![1], None, RoadmapState::Done),
        ]
    );
    assert_eq!(by_default.tasks[2].title, "Three");
    assert_eq!(by_default.states.done, 3);
    assert!(!folded.done_shown);
    assert_eq!(numbers(&folded), [4, 5]);
    assert_eq!(folded.states.done, 3, "the counts say what was folded");
    assert!(folded_read.done.is_empty(), "a fold reads none");
    assert_eq!(numbers(&shown_for_a_milestone), [5, 3, 1, 2]);
    assert_eq!(
        milestone_read.done.len(),
        3,
        "a scope of four tasks shows them by default"
    );
    assert!(later.done_shown);
    assert_eq!(numbers(&later), [4]);
    assert_eq!(
        narrow_read
            .done
            .iter()
            .map(|task| task.number)
            .collect::<Vec<_>>(),
        [3, 1],
        "no more is read than the cut can answer"
    );

    Ok(())
}

pub(crate) async fn a_roadmap_counts_checkpoints_in_scope_and_names_one_its_chain_passes(
    store: &dyn Store,
) -> TestResult {
    // Arrange: checkpoint #1 under M2 starts the chain #1, #2, #3 that ends
    // under M1, and checkpoint #4 under M1 is done with nothing needed.
    seed(store).await?;
    let project = key()?;
    store
        .create_milestone(&project, new_milestone("Later")?)
        .await?;
    for (title, milestone, kind) in [
        ("Plan", 2, TaskKind::Checkpoint),
        ("Build", 1, TaskKind::Task),
        ("Ship", 1, TaskKind::Task),
        ("Plan later", 1, TaskKind::Checkpoint),
    ] {
        let task = NewTask {
            kind: KindChange {
                review: None,
                spike: None,
                found_in: None,
                kind,
            },
            ..new_task_in(title, milestone)?
        };
        store.create_task(&project, task).await?;
    }
    depend(store, 2, &[1]).await?;
    depend(store, 3, &[2]).await?;
    store
        .claim_task(&project, 4, claim(octocat(), "clm_4", at(0), false)?)
        .await?;
    store
        .finish_task(
            &project,
            4,
            SecretHash::of("clm_4"),
            &octocat(),
            Finish {
                nothing_needed: true,
                ..Finish::new("Nothing to plan", None)?
            },
            TEST_NOW_MS,
        )
        .await?;

    // Act
    let all = built(store, RoadmapScope::All).await?;
    let first = built_asking(store, RoadmapScope::Milestone(1), Some(DoneWork::Show)).await?;
    let second = built(store, RoadmapScope::Milestone(2)).await?;

    // Assert
    let kinds: Vec<(u64, TaskKind)> = all
        .chain
        .iter()
        .map(|step| (step.number, step.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            (1, TaskKind::Checkpoint),
            (2, TaskKind::Task),
            (3, TaskKind::Task)
        ]
    );
    assert_eq!((all.checkpoints, all.chain_passes_checkpoint), (1, true));
    assert_eq!(
        (first.checkpoints, first.chain_passes_checkpoint),
        (0, true),
        "M1's chain passes M2's checkpoint, which M1 does not count"
    );
    let done: Vec<(u64, TaskKind, RoadmapState)> = first
        .tasks
        .iter()
        .filter(|task| task.state == RoadmapState::Done)
        .map(|task| (task.number, task.kind, task.state))
        .collect();
    assert_eq!(done, [(4, TaskKind::Checkpoint, RoadmapState::Done)]);
    assert_eq!(
        (second.checkpoints, second.chain_passes_checkpoint),
        (1, true)
    );

    Ok(())
}
