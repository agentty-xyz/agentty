//! The onboarding funnel the Admin page reads.

use ag_sync_types::funnel::OnboardingFunnel;

use super::support_test::{TestResult, at, claim, new_task, owned, project};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::funnel::Window;
use crate::domain::onboarding;
use crate::domain::project::{Project, ProjectAccess};
use crate::domain::secret::SecretHash;
use crate::domain::task::Finish;
use crate::service::test_support::{OWNER, octocat};
use crate::store::{NewTask, Store};

/// Creates the project `key`, `offset_ms` after [`TEST_NOW_MS`], with its
/// onboarding milestone and its one onboarding task, as creating a project
/// does.
async fn onboarded(store: &dyn Store, key: &str, offset_ms: u64) -> TestResult<ProjectAccess> {
    let created = Project {
        created_at_ms: TEST_NOW_MS + offset_ms,
        ..project(key)?
    };
    let seed = onboarding::seed(&created, &octocat(), at(offset_ms))?;
    store.create_project(created, seed).await?;

    owned(key, OWNER)
}

/// Has the session of `claim_id` claim task `number` of `access` at
/// `offset_ms` and finish it a millisecond later.
async fn claim_and_finish(
    store: &dyn Store,
    access: &ProjectAccess,
    number: u64,
    claim_id: &str,
    offset_ms: u64,
) -> TestResult {
    store
        .claim_task(
            access,
            number,
            claim(octocat(), claim_id, at(offset_ms), false)?,
        )
        .await?;
    store
        .finish_task(
            access,
            number,
            SecretHash::of(claim_id),
            &octocat(),
            Finish::new("Done", None)?,
            TEST_NOW_MS + offset_ms + 1,
        )
        .await?;

    Ok(())
}

fn window(from_offset_ms: u64, to_offset_ms: u64) -> Window {
    Window {
        from_ms: TEST_NOW_MS + from_offset_ms,
        to_ms: TEST_NOW_MS + to_offset_ms,
    }
}

pub(crate) async fn the_funnel_counts_each_step_of_the_projects_created_in_the_window(
    store: &dyn Store,
) -> TestResult {
    // Arrange: `full` goes through every step, `labeled` only has an agent
    // file a task under a session label, `idle` is seeded and untouched,
    // `later` is created at the window's end and finishes its onboarding
    // task.
    let full = onboarded(store, "full", 0).await?;
    claim_and_finish(store, &full, 1, "clm_full_1", 5).await?;
    store
        .create_task(
            &full,
            NewTask {
                staleness: at(10),
                ..new_task("Other")?
            },
        )
        .await?;
    claim_and_finish(store, &full, 2, "clm_full_2", 20).await?;
    let labeled = onboarded(store, "labeled", 10).await?;
    store
        .create_task(
            &labeled,
            NewTask {
                session: Some("studio".to_owned()),
                staleness: at(11),
                ..new_task("Filed")?
            },
        )
        .await?;
    onboarded(store, "idle", 20).await?;
    let later = onboarded(store, "later", 100).await?;
    claim_and_finish(store, &later, 1, "clm_later", 101).await?;

    // Act
    let all = store.onboarding_funnel(window(0, 100)).await?;
    let one = store.onboarding_funnel(window(10, 11)).await?;
    let none = store.onboarding_funnel(window(30, 100)).await?;
    let wide = store.onboarding_funnel(window(0, 101)).await?;

    // Assert
    assert_eq!(
        all,
        OnboardingFunnel {
            agent_connected: 2,
            created: 3,
            from_ms: TEST_NOW_MS,
            repository_set_up: 1,
            task_claimed: 1,
            task_done: 1,
            to_ms: TEST_NOW_MS + 100,
        },
        "a project created at the end of the window is not in it"
    );
    assert_eq!(
        (one.created, one.agent_connected, one.task_claimed),
        (1, 1, 0),
        "a session label alone connects an agent"
    );
    assert_eq!(
        (none.created, none.agent_connected, none.repository_set_up),
        (0, 0, 0),
        "a window without a project counts nothing"
    );
    assert_eq!(wide.created, 4);
    assert_eq!(
        (wide.repository_set_up, wide.task_claimed, wide.task_done),
        (2, 1, 1),
        "finishing the onboarding task sets up the repository, not a first task"
    );

    Ok(())
}
