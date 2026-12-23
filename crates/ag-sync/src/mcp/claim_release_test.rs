//! The date before which a stale claim is not released, as `project_context`
//! names it.

use std::sync::Arc;

use ag_sync_types::limit::CLAIM_WARNING_MS;
use serde_json::json;

use super::{Fixture, TestResult};
use crate::domain::claim::ClaimRelease;
use crate::mcp::{McpCaller, SyncMcp};
use crate::service::test_support::{Harness, STALE_AFTER_MS, hubot, octocat};

/// Returns the lines of `project_context` that name task 1 or 2, as `octocat`
/// reads it from a server that releases claims as `claim_release` says: a claim
/// of its own and one of another account have been stale for `stale_ms`.
async fn rows(claim_release: ClaimRelease, stale_ms: u64) -> TestResult<Vec<String>> {
    let harness = Harness::new().await.map_err(|error| format!("{error:?}"))?;
    let service = harness
        .unplanned_service()
        .with_claim_release(claim_release);
    let caller = |account| McpCaller {
        account,
        project: Some(harness.project.clone()),
        project_scope: None,
    };
    let fixture = Fixture {
        clock: harness.clock.clone(),
        hubot: caller(hubot()),
        octocat: caller(octocat()),
        server: SyncMcp::new(Arc::new(service), true),
        service: Arc::clone(&harness.service),
        store: Arc::clone(&harness.store),
    };
    fixture.claimed("Add search").await?;
    fixture
        .ok(
            "create_task",
            json!({
                "acceptance_criteria": ["It works"],
                "brief": "Goal",
                "claim": false,
                "human_input": { "level": "none" },
                "milestone": 1,
                "title": "Speed up the diff view",
            }),
        )
        .await?;
    let claim = json!({ "number": 2 });
    let (refused, text) = fixture.call(&fixture.hubot, "claim_task", claim).await?;
    assert!(!refused, "{text}");
    fixture.clock.advance(STALE_AFTER_MS + 1 + stale_ms);
    let context = fixture.ok("project_context", json!({})).await?;

    Ok(context
        .lines()
        .filter(|line| line.starts_with("#1 [stale") || line.starts_with("#2 [stale"))
        .map(str::to_owned)
        .collect())
}

#[tokio::test]
async fn each_stale_claim_names_the_date_before_which_it_is_not_released() -> TestResult {
    // Arrange: the claims were taken at 2026-11-24T10:00:00Z.
    let on_time = "(released not before 2026-11-27)";
    let late = "(released not before 2026-12-06)";

    // Act
    let at_once = rows(ClaimRelease::On, 0).await?;
    let unwarned_for_ten_days = rows(ClaimRelease::On, 10 * CLAIM_WARNING_MS).await?;

    // Assert
    assert_eq!(at_once.len(), 2, "{at_once:?}");
    assert!(
        at_once.iter().all(|row| row.ends_with(on_time)),
        "{at_once:?}"
    );
    assert!(
        unwarned_for_ten_days.iter().all(|row| row.ends_with(late)),
        "{unwarned_for_ten_days:?}"
    );

    Ok(())
}

#[tokio::test]
async fn a_server_that_releases_no_claim_names_no_date() -> TestResult {
    // Act
    let rows = rows(ClaimRelease::Off, 0).await?;

    // Assert
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows.iter().all(|row| !row.contains("released")), "{rows:?}");

    Ok(())
}
