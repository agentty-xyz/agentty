//! The use cases of workers over the in-memory store and a manual clock.

use ag_sync_types::limit::{WORKER_OFFLINE_AFTER_MS, WORKERS_MAX};
use ag_sync_types::worker::{MemoryPressure, WorkerReport};

use super::test_support::{Harness, hubot, octocat};
use crate::domain::refusal::{Refusal, SyncError};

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
    assert_eq!(listed, Vec::new());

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
    assert_eq!(service.workers(account).await?.len(), WORKERS_MAX);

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
    let states: Vec<(&str, bool)> = listed
        .iter()
        .map(|worker| (worker.report.name.as_str(), worker.online))
        .collect();
    assert_eq!(states, [("desk", true), ("laptop", false)]);
    assert!(removed.is_ok());
    assert_eq!(after.len(), 1);

    Ok(())
}
