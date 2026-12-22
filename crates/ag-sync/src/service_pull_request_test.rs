//! The use case of a closed pull request, over the in-memory store: what it
//! counts, whom it wakes, and how it meets a store that fails or moved on.

use std::sync::Arc;
use std::time::Duration;

use ag_sync_types::model::TaskLink;
use tokio::sync::Notify;

use super::test_support::{Harness, OWNER, STALE_AFTER_MS, STRANGER, access, failing_service};
use super::{LinkedTask, SyncService};
use crate::clock::Clock;
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::project::{Project, ProjectAccess};
use crate::domain::pull_request::{AppliedCounts, ClosedPullRequest};
use crate::domain::refusal::SyncError;
use crate::entropy::test_support::CountingEntropy;
use crate::store::contract::support_test::{new_milestone, new_task, project};
use crate::store::{NewTask, Seed, Store};

/// Result type of the suite.
type TestResult = Result<(), SyncError>;

/// The key of the project the suite closes pull requests of.
const KEY: &str = "bakery";

/// The repository the project lists.
const REPOSITORY: &str = "acme/app";

/// Returns pull request `number` merged into the default branch.
fn merge(number: u64) -> ClosedPullRequest {
    ClosedPullRequest {
        closed_at_ms: TEST_NOW_MS,
        into_default_branch: true,
        merged: true,
        number,
        repository: REPOSITORY.to_owned(),
    }
}

/// A service with a wake for each worker, over a store that holds the
/// project [`KEY`].
struct Woken {
    embedding: Arc<Notify>,
    harness: Harness,
    notice: Arc<Notify>,
    project: ProjectAccess,
    service: SyncService,
    wait: Arc<Notify>,
}

impl Woken {
    async fn new() -> Result<Self, SyncError> {
        let harness = Harness::new().await?;
        let owned = access(OWNER, OWNER, KEY)?;
        let listing = Project {
            repositories: vec![REPOSITORY.to_owned()],
            ..project(KEY)?
        };
        harness
            .store
            .create_project(listing, Seed::default())
            .await?;
        harness
            .store
            .create_milestone(&owned, new_milestone("Ship")?)
            .await?;
        let [embedding, notice, wait] = std::array::from_fn(|_| Arc::new(Notify::new()));
        let service = SyncService::new(
            Arc::clone(&harness.store) as Arc<dyn Store>,
            Arc::new(harness.clock.clone()),
            Arc::new(CountingEntropy::default()),
            STALE_AFTER_MS,
            Arc::clone(&embedding),
        )
        .with_notice_wake(Some(Arc::clone(&notice)))
        .with_wait_wake(Some(Arc::clone(&wait)));

        Ok(Self {
            embedding,
            harness,
            notice,
            project: owned,
            service,
            wait,
        })
    }

    /// Files a task that links pull request `number`, whose work is a task's
    /// a merge finishes unless `person` has a criterion ask for the owner.
    async fn file(&self, number: u64, person: bool) -> TestResult {
        let task = new_task(&format!("Task of {number}"))?;
        let criterion = if person {
            "The owner approves it"
        } else {
            "It works"
        };
        self.harness
            .store
            .create_task(
                &self.project,
                NewTask {
                    draft: task.draft.clone().with_criteria(&[criterion.to_owned()])?,
                    links: vec![TaskLink {
                        label: None,
                        target: format!("https://github.com/{REPOSITORY}/pull/{number}"),
                    }],
                    repository: Some(REPOSITORY.to_owned()),
                    ..task
                },
            )
            .await?;

        Ok(())
    }

    /// Returns whether the embedder, the question notifier, and the wait
    /// worker were each woken since the last call.
    async fn woken(&self) -> [bool; 3] {
        let mut woken = [false; 3];
        for (woke, wake) in woken
            .iter_mut()
            .zip([&self.embedding, &self.notice, &self.wait])
        {
            *woke = tokio::time::timeout(Duration::ZERO, wake.notified())
                .await
                .is_ok();
        }

        woken
    }
}

#[tokio::test]
async fn a_closed_pull_request_counts_what_it_did_and_wakes_the_workers_it_concerns() -> TestResult
{
    // Arrange: pull request 12 is linked by three tasks, one of which needs a
    // person, and 13 by one that does too.
    let woken = Woken::new().await?;
    for (number, person) in [(12, false), (12, true), (12, false), (13, true)] {
        woken.file(number, person).await?;
    }
    woken.harness.clock.advance(5);

    // Act
    let none = woken
        .service
        .pull_request_closed(&merge(12), &[STRANGER])
        .await?;
    let after_none = woken.woken().await;
    let first = woken
        .service
        .pull_request_closed(&merge(12), &[OWNER])
        .await?;
    let after_first = woken.woken().await;
    let again = woken
        .service
        .pull_request_closed(&merge(12), &[OWNER])
        .await?;
    let after_again = woken.woken().await;
    let noted = woken
        .service
        .pull_request_closed(&merge(13), &[OWNER])
        .await?;
    let after_noted = woken.woken().await;
    let finished = woken
        .harness
        .store
        .task(&woken.project, 1, None)
        .await?
        .entry
        .task;

    // Assert
    assert_eq!(none, AppliedCounts::default());
    assert_eq!(after_none, [false; 3]);
    assert_eq!(
        first,
        AppliedCounts {
            finished: 2,
            noted: 1,
            unchanged: 0
        }
    );
    assert_eq!(after_first, [true; 3]);
    assert_eq!(
        again,
        AppliedCounts {
            finished: 0,
            noted: 0,
            unchanged: 1
        },
        "the finished tasks are open no more, and the noted one keeps its note"
    );
    assert_eq!(after_again, [false; 3]);
    assert_eq!(noted.noted, 1);
    assert_eq!(after_noted, [false, true, true], "a note changes no text");
    assert_eq!(
        finished.closed_at_ms,
        Some(woken.harness.clock.now_ms()),
        "a task closes when Sync is told, not when the pull request did"
    );

    Ok(())
}

#[tokio::test]
async fn a_project_handed_on_since_the_read_is_unchanged_and_the_next_task_is_still_reached()
-> TestResult {
    // Arrange
    let woken = Woken::new().await?;
    woken.file(12, false).await?;
    let linked = vec![
        LinkedTask {
            number: 1,
            project: access(STRANGER, STRANGER, KEY)?.project,
        },
        LinkedTask {
            number: 1,
            project: woken.project.project.clone(),
        },
    ];

    // Act
    let counts = woken.service.apply_pull_request(&merge(12), linked).await?;

    // Assert
    assert_eq!(
        counts,
        AppliedCounts {
            finished: 1,
            noted: 0,
            unchanged: 1
        }
    );

    Ok(())
}

#[tokio::test]
async fn a_failure_of_the_store_reaches_the_caller() -> TestResult {
    // Arrange
    let service = failing_service(None);
    let linked = vec![LinkedTask {
        number: 1,
        project: access(OWNER, OWNER, KEY)?.project,
    }];

    // Act
    let read = service.pull_request_closed(&merge(12), &[OWNER]).await;
    let write = service.apply_pull_request(&merge(12), linked).await;

    // Assert
    assert!(matches!(read, Err(SyncError::Internal(_))), "{read:?}");
    assert!(matches!(write, Err(SyncError::Internal(_))), "{write:?}");

    Ok(())
}
