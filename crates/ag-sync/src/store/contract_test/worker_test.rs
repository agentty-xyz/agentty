//! Workers: one latest report per account and name whatever the letter case,
//! kept to the account's limit, read per account, and removed only once
//! offline.

use ag_sync_types::limit::{WORKER_OFFLINE_AFTER_MS, WORKERS_MAX};
use ag_sync_types::worker::{MemoryPressure, WorkerReport};
use futures_util::future::join_all;

use super::support_test::TestResult;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::worker::Reported;
use crate::service::test_support::{hubot, octocat};
use crate::store::Store;

/// Returns the report of the worker `name` in the pool `pool`.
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
        repositories: vec!["octo/widgets".to_owned(), "octo/gadgets".to_owned()],
    }
}

/// Returns the names of `workers`, in order.
fn names(workers: &[Reported]) -> Vec<&str> {
    workers
        .iter()
        .map(|worker| worker.report.name.as_str())
        .collect()
}

/// Returns whether `outcome` is a refusal of the kind `matches` decides.
fn refused<Value>(outcome: &Result<Value, SyncError>, matches: fn(&Refusal) -> bool) -> bool {
    matches!(outcome, Err(SyncError::Refused(refusal)) if matches(refusal))
}

pub(crate) async fn a_report_adds_a_worker_and_a_later_report_of_its_name_replaces_it(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    let account = octocat().github_id;
    let first = store
        .report_worker(account, report("Studio", "home"), 1_000)
        .await?;
    let moved = WorkerReport {
        cores: 4,
        disk_floor_gb: Some(20),
        disk_free_gb: 40,
        disk_total_gb: 256,
        load_1m: 0.25,
        load_5m: 0.5,
        load_15m: 1.0 / 3.0,
        max_slots: 2,
        memory_pressure: MemoryPressure::Warn,
        repositories: Vec::new(),
        ..report("STUDIO", "office")
    };

    // Act
    let second = store.report_worker(account, moved.clone(), 2_000).await?;
    let listed = store.workers(account).await?;

    // Assert
    assert_eq!(first.reported_at_ms, 1_000);
    assert_eq!(first.report, report("Studio", "home"));
    assert_eq!(
        second,
        Reported {
            report: moved,
            reported_at_ms: 2_000
        }
    );
    assert_eq!(listed, [second]);

    Ok(())
}

pub(crate) async fn an_account_reads_only_its_own_workers_by_name(store: &dyn Store) -> TestResult {
    // Arrange
    let account = octocat().github_id;
    for name in ["beta", "Alpha", "gamma"] {
        store
            .report_worker(account, report(name, "home"), 1_000)
            .await?;
    }
    store
        .report_worker(hubot().github_id, report("alpha", "away"), 1_000)
        .await?;

    // Act
    let mine = store.workers(account).await?;
    let theirs = store.workers(hubot().github_id).await?;
    let nobody = store.workers(9).await?;

    // Assert
    assert_eq!(names(&mine), ["Alpha", "beta", "gamma"]);
    assert_eq!(names(&theirs), ["alpha"]);
    assert_eq!(theirs[0].report.pool, "away");
    assert_eq!(nobody, Vec::new());

    Ok(())
}

pub(crate) async fn the_fifty_first_worker_is_refused_and_a_known_name_still_reports(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    let account = octocat().github_id;
    for number in 0..WORKERS_MAX {
        store
            .report_worker(account, report(&format!("machine-{number}"), "home"), 1_000)
            .await?;
    }

    // Act
    let extra = store
        .report_worker(account, report("machine-extra", "home"), 2_000)
        .await;
    let known = store
        .report_worker(account, report("MACHINE-7", "office"), 2_000)
        .await;
    let other = store
        .report_worker(hubot().github_id, report("machine-extra", "home"), 2_000)
        .await;

    // Assert
    assert!(refused(&extra, |refusal| matches!(
        refusal,
        Refusal::LimitReached(message) if message.contains("50 workers")
    )));
    assert!(known.is_ok());
    assert!(other.is_ok());
    let listed = store.workers(account).await?;
    assert_eq!(listed.len(), WORKERS_MAX);
    assert!(
        listed
            .iter()
            .all(|worker| worker.report.name != "machine-extra")
    );
    let replaced = listed
        .iter()
        .find(|worker| worker.report.name == "MACHINE-7");
    assert_eq!(
        replaced.map(|worker| worker.report.pool.as_str()),
        Some("office")
    );
    assert!(
        listed
            .iter()
            .all(|worker| worker.report.name != "machine-7")
    );

    Ok(())
}

pub(crate) async fn simultaneous_reports_of_new_names_keep_to_the_limit(
    store: &dyn Store,
) -> TestResult {
    // Arrange: the account holds one worker short of its limit, and four new
    // names report at once.
    let account = octocat().github_id;
    for number in 0..WORKERS_MAX - 1 {
        store
            .report_worker(account, report(&format!("machine-{number}"), "home"), 1_000)
            .await?;
    }

    // Act
    let reported = join_all((0..4).map(|number| async move {
        store
            .report_worker(account, report(&format!("racing-{number}"), "home"), 2_000)
            .await
    }))
    .await;

    // Assert
    let stored = reported.iter().filter(|outcome| outcome.is_ok()).count();
    assert_eq!(stored, 1, "{reported:?}");
    assert!(reported.iter().all(|outcome| {
        outcome.is_ok()
            || refused(outcome, |refusal| {
                matches!(refusal, Refusal::LimitReached(_))
            })
    }));
    assert_eq!(store.workers(account).await?.len(), WORKERS_MAX);

    Ok(())
}

pub(crate) async fn an_online_worker_is_not_removed_and_an_offline_one_loses_only_its_row(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    let account = octocat().github_id;
    for (owner, name) in [
        (account, "Studio"),
        (account, "laptop"),
        (hubot().github_id, "studio"),
    ] {
        store
            .report_worker(owner, report(name, "home"), 1_000)
            .await?;
    }
    let silent_ms = 1_000 + WORKER_OFFLINE_AFTER_MS + 1;
    let online_refusal =
        |refusal: &Refusal| matches!(refusal, Refusal::WorkerOnline(name) if name == "Studio");
    let not_found = |refusal: &Refusal| matches!(refusal, Refusal::WorkerNotFound);

    // Act
    let online = store
        .remove_worker(account, "STUDIO", 1_000 + WORKER_OFFLINE_AFTER_MS)
        .await;
    let unknown = store.remove_worker(account, "desktop", silent_ms).await;
    let after_online = store.workers(account).await?;
    let offline = store.remove_worker(account, "STUDIO", silent_ms).await;
    let again = store.remove_worker(account, "Studio", silent_ms).await;

    // Assert
    assert!(refused(&online, online_refusal));
    assert!(refused(&unknown, not_found));
    assert_eq!(names(&after_online), ["laptop", "Studio"]);
    assert!(offline.is_ok());
    assert!(refused(&again, not_found));
    assert_eq!(names(&store.workers(account).await?), ["laptop"]);
    assert_eq!(names(&store.workers(hubot().github_id).await?), ["studio"]);

    Ok(())
}
