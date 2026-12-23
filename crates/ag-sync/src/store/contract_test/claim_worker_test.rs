//! Claims that name a worker: only one of the account's workers, kept on the
//! claim, guarded from another worker's takeover, and read back as what the
//! account's workers run.

use ag_sync_types::worker::{MemoryPressure, WorkerReport};

use super::support_test::{
    Joinable, OWNER, STRANGER, TestResult, at, claim, create_tasks, key, new_milestone, new_task,
    owned, project, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::claim::ClaimRequest;
use crate::domain::project::ProjectAccess;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::service::test_support::{STALE_AFTER_MS, hubot, octocat};
use crate::store::{Releaser, Seed, Store};

/// Returns the report of the worker `name` in the pool `home`.
fn report(name: &str) -> WorkerReport {
    WorkerReport {
        cores: 8,
        disk_floor_gb: None,
        disk_free_gb: 120,
        disk_total_gb: 500,
        load_1m: 1.0,
        load_5m: 1.0,
        load_15m: 1.0,
        max_slots: 4,
        memory_pressure: MemoryPressure::Normal,
        name: name.to_owned(),
        pool: "home".to_owned(),
        repositories: Vec::new(),
    }
}

/// Reports `octocat`'s workers `Studio` and `laptop`, and `hubot`'s worker
/// `tower`.
pub(super) async fn report_workers(store: &dyn Store) -> TestResult {
    store
        .report_worker(octocat().github_id, report("Studio"), TEST_NOW_MS)
        .await?;
    store
        .report_worker(octocat().github_id, report("laptop"), TEST_NOW_MS)
        .await?;
    store
        .report_worker(hubot().github_id, report("tower"), TEST_NOW_MS)
        .await?;

    Ok(())
}

/// Returns `octocat`'s request, at `offset_ms`, for a claim `claim_id` for
/// the worker `worker`.
fn for_worker(
    claim_id: &str,
    offset_ms: u64,
    takeover: bool,
    worker: Option<&str>,
) -> TestResult<ClaimRequest> {
    Ok(claim(octocat(), claim_id, at(offset_ms), takeover)?.for_worker(worker))
}

/// Returns whether `outcome` refuses the claim naming `worker`.
fn refuses_worker<Value>(outcome: &Result<Value, SyncError>) -> bool {
    matches!(
        outcome,
        Err(SyncError::Refused(Refusal::Invalid(message))) if message.starts_with("worker must")
    )
}

pub(crate) async fn a_claim_names_one_of_the_accounts_workers_and_refuses_any_other(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One", "Two"]).await?;
    report_workers(store).await?;
    let held_new = crate::store::NewTask {
        claim: Some(for_worker("clm_new", 0, false, Some("LAPTOP"))?),
        ..new_task("Three")?
    };
    let refused_new = crate::store::NewTask {
        claim: Some(for_worker("clm_bad", 0, false, Some("tower"))?),
        ..new_task("Four")?
    };

    // Act
    let claimed = store
        .claim_task(&key()?, 1, for_worker("clm_1", 0, false, Some("studio"))?)
        .await?;
    let unknown = store
        .claim_task(&key()?, 2, for_worker("clm_2", 0, false, Some("desk"))?)
        .await;
    let another_accounts = store
        .claim_task(&key()?, 2, for_worker("clm_2", 0, false, Some("tower"))?)
        .await;
    let created = store.create_task(&key()?, held_new).await?;
    let not_created = store.create_task(&key()?, refused_new).await;
    let read = store.task(&key()?, 1, Some(0)).await?;
    let second = store.task(&key()?, 2, Some(0)).await?;

    // Assert
    assert_eq!(
        claimed.entry.hold.and_then(|hold| hold.worker).as_deref(),
        Some("Studio")
    );
    assert_eq!(
        read.entry
            .hold
            .and_then(|hold| hold.to_api(at(0)).worker)
            .as_deref(),
        Some("Studio")
    );
    assert!(refuses_worker(&unknown));
    assert!(refuses_worker(&another_accounts));
    assert_eq!(second.entry.hold, None);
    assert_eq!(
        created.value.hold.and_then(|hold| hold.worker).as_deref(),
        Some("laptop")
    );
    assert!(refuses_worker(&not_created));
    assert!(matches!(
        store.task(&key()?, 4, Some(0)).await,
        Err(SyncError::Refused(Refusal::TaskNotFound(4)))
    ));

    Ok(())
}

pub(crate) async fn one_worker_never_takes_over_another_workers_live_claim(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One", "Two"]).await?;
    report_workers(store).await?;
    store
        .claim_task(&key()?, 1, for_worker("clm_1", 0, false, Some("Studio"))?)
        .await?;
    store
        .claim_task(&key()?, 2, for_worker("clm_2", 0, false, Some("Studio"))?)
        .await?;

    // Act
    let other_worker = store
        .claim_task(&key()?, 1, for_worker("clm_l", 1, true, Some("laptop"))?)
        .await;
    let same_worker = store
        .claim_task(&key()?, 1, for_worker("clm_s", 2, true, Some("studio"))?)
        .await?;
    let no_worker = store
        .claim_task(&key()?, 1, for_worker("clm_n", 3, true, None)?)
        .await?;
    let stale = store
        .claim_task(
            &key()?,
            2,
            for_worker("clm_t", STALE_AFTER_MS + 1, true, Some("laptop"))?,
        )
        .await?;

    // Assert
    assert!(matches!(
        other_worker,
        Err(SyncError::Refused(Refusal::TaskHeld {
            number: 1,
            takeover_refused: true,
            ..
        }))
    ));
    assert_eq!(
        same_worker.replaced.and_then(|hold| hold.worker).as_deref(),
        Some("Studio")
    );
    assert_eq!(no_worker.entry.hold.and_then(|hold| hold.worker), None);
    assert_eq!(
        stale.entry.hold.and_then(|hold| hold.worker).as_deref(),
        Some("laptop")
    );

    Ok(())
}

pub(crate) async fn an_accounts_worker_claims_are_its_live_claims_that_name_a_worker(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One", "Two", "Three", "Four"]).await?;
    report_workers(store).await?;
    store
        .claim_task(&key()?, 3, for_worker("clm_3", 0, false, Some("laptop"))?)
        .await?;
    store
        .claim_task(&key()?, 1, for_worker("clm_1", 0, false, Some("Studio"))?)
        .await?;
    store
        .claim_task(&key()?, 2, for_worker("clm_2", 0, false, Some("Studio"))?)
        .await?;
    store
        .claim_task(&key()?, 4, for_worker("clm_4", 0, false, None)?)
        .await?;
    store
        .release_task(
            &key()?,
            2,
            Releaser::Holder {
                note: None,
                proof: SecretHash::of("clm_2"),
            },
            &octocat(),
            TEST_NOW_MS + 1,
        )
        .await?;

    // Act
    let claims = store.worker_claims(octocat().github_id).await?;
    let others = store.worker_claims(hubot().github_id).await?;

    // Assert
    let read: Vec<(&str, u64, &str, Option<&str>)> = claims
        .iter()
        .map(|claim| {
            (
                claim.project.as_str(),
                claim.number,
                claim.title.as_str(),
                claim.hold.worker.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        read,
        [
            ("acme", 1, "One", Some("Studio")),
            ("acme", 3, "Three", Some("laptop")),
        ]
    );
    assert_eq!(others, Vec::new());

    Ok(())
}

pub(crate) async fn worker_claims_are_the_accounts_own_in_its_projects_quiet_ones_included(
    store: &dyn Joinable,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One", "Two", "Three"]).await?;
    let beta = owned("beta", OWNER)?;
    store
        .create_project(project("beta")?, Seed::default())
        .await?;
    store
        .create_milestone(&beta, new_milestone("Ship")?)
        .await?;
    store.create_task(&beta, new_task("Other")?).await?;
    store.join(&key()?.project, STRANGER).await?;
    report_workers(store).await?;
    let shared = ProjectAccess {
        member: STRANGER,
        project: key()?.project,
    };
    let later = STALE_AFTER_MS * 2;
    store
        .claim_task(&beta, 1, for_worker("clm_b1", 0, false, Some("Studio"))?)
        .await?;
    store
        .claim_task(
            &key()?,
            3,
            for_worker("clm_3", later, false, Some("laptop"))?,
        )
        .await?;
    store
        .claim_task(
            &key()?,
            2,
            for_worker("clm_2", later, false, Some("Studio"))?,
        )
        .await?;
    store
        .claim_task(
            &shared,
            1,
            claim(hubot(), "clm_h", at(later), false)?.for_worker(Some("tower")),
        )
        .await?;

    // Act
    let own = store.worker_claims(octocat().github_id).await?;
    let member = store.worker_claims(hubot().github_id).await?;
    store.leave(&key()?.project, STRANGER).await?;
    let left = store.worker_claims(hubot().github_id).await?;

    // Assert
    let read: Vec<(&str, u64, &str, Option<&str>, u64)> = own
        .iter()
        .map(|claim| {
            (
                claim.project.as_str(),
                claim.number,
                claim.title.as_str(),
                claim.hold.worker.as_deref(),
                claim.hold.last_activity_at_ms,
            )
        })
        .collect();
    assert_eq!(
        read,
        [
            ("acme", 2, "Two", Some("Studio"), TEST_NOW_MS + later),
            ("acme", 3, "Three", Some("laptop"), TEST_NOW_MS + later),
            ("beta", 1, "Other", Some("Studio"), TEST_NOW_MS),
        ],
        "only the account's own claims, by project key and task number, the quiet one kept"
    );
    let theirs: Vec<(&str, u64, Option<&str>)> = member
        .iter()
        .map(|claim| {
            (
                claim.project.as_str(),
                claim.number,
                claim.hold.worker.as_deref(),
            )
        })
        .collect();
    assert_eq!(theirs, [("acme", 1, Some("tower"))]);
    assert_eq!(
        left,
        Vec::new(),
        "a project it left holds no worker claim of it"
    );

    Ok(())
}
