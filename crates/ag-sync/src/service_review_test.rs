//! Use cases of finishing a review and of reading how the lenses stand,
//! over the in-memory store.

use ag_sync_types::human_input::Forecast;
use ag_sync_types::model::TaskKind;
use ag_sync_types::review::{
    Finding, Lens, Outcome as Found, Proposal, ProposalKind, Report, Schedule, Severity,
};
use ag_sync_types::spike::Draft;

use super::TaskRequest;
use super::test_support::{Harness, actor, octocat};
use crate::body::FinishTask;
use crate::clock::Clock;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::review::{Outcome, Request};
use crate::store::Store;

/// Result type of the suite.
type TestResult = Result<(), SyncError>;

/// One day, in milliseconds.
const DAY_MS: u64 = 24 * 60 * 60 * 1_000;

/// Returns the enabled schedule of `lens` that files in milestone 1 every
/// 14 days.
fn schedule(lens: Lens) -> Schedule {
    Schedule {
        enabled: true,
        every_days: 14,
        lens,
        milestone: 1,
        next_due_at_ms: None,
        on_dependency_change: false,
        scope: "Advisories".to_owned(),
        time_box_hours: 4,
    }
}

/// Keeps the schedule of `lens` and files its review as task `number`, which
/// `octocat` then holds, and returns the claim.
async fn hold_review(harness: &Harness, lens: Lens, number: u64) -> Result<String, SyncError> {
    harness
        .store
        .set_review_schedule(
            &harness.project,
            &schedule(lens),
            &octocat(),
            harness.clock.now_ms(),
        )
        .await?;
    let filed = harness
        .store
        .file_due_review(
            &harness.project,
            lens,
            &Request {
                board: None,
                brief: "Scope".to_owned(),
                since_ms: 0,
                since_seq: 0,
            },
            harness.clock.now_ms(),
        )
        .await?;
    assert!(matches!(filed, Outcome::Filed(_)), "{filed:?}");

    Ok(harness
        .service
        .claim_task(
            &harness.project,
            &octocat(),
            number,
            Some("api"),
            false,
            None,
        )
        .await?
        .claim_id)
}

/// Returns the request that files a follow-up task of review `review`.
fn follow_up(review: u64, title: &str) -> TaskRequest {
    TaskRequest {
        acceptance_criteria: vec!["It works".to_owned()],
        brief: format!("Goal of {title}"),
        claim: false,
        depends_on: Vec::new(),
        follows_up: Some(review),
        found_in: None,
        human_input: Some(Forecast::none()),
        kind: TaskKind::Task,
        links: Vec::new(),
        milestone: 1,
        not_duplicates: Vec::new(),
        repository: None,
        session: Some("api".to_owned()),
        spike: Draft::default(),
        title: title.to_owned(),
        worker: None,
    }
}

#[tokio::test]
async fn the_board_health_reads_as_the_status_reads_it() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;

    // Act
    let board = service.board_health(project).await?;
    let status = service.status(project).await?;

    // Assert
    assert_eq!(status.health, Some(board));

    Ok(())
}

#[tokio::test]
async fn a_review_is_finished_with_its_record_and_the_context_reads_how_each_lens_stands()
-> TestResult {
    // Arrange: a security review that files one follow-up and proposes a
    // milestone, and a docs lens scheduled and never reviewed.
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let claim = hold_review(&harness, Lens::Security, 1).await?;
    harness
        .store
        .set_review_schedule(
            project,
            &schedule(Lens::Docs),
            &octocat(),
            harness.clock.now_ms(),
        )
        .await?;
    harness
        .store
        .set_review_schedule(
            project,
            &schedule(Lens::Board),
            &octocat(),
            harness.clock.now_ms(),
        )
        .await?;
    let follow_up_task = service
        .create_task(project, &octocat(), &follow_up(1, "Patch the parser"))
        .await?
        .task
        .number;
    let report = Report {
        findings: vec![Finding {
            outcome: Found::Filed(follow_up_task),
            severity: Severity::High,
            title: "An advisory affects the parser".to_owned(),
        }],
        proposals: vec![Proposal {
            kind: ProposalKind::NewMilestone,
            milestone: None,
            severity: Severity::Medium,
            text: "Split the parser out".to_owned(),
            title: "Split the parser".to_owned(),
        }],
        ..Report::default()
    };

    // Act
    let refused = service
        .finish_reviewed(
            project,
            &octocat(),
            1,
            &claim,
            ("Reviewed", None, false, None),
            (None, None),
        )
        .await;
    let finished = service
        .finish_reviewed(
            project,
            &octocat(),
            1,
            &claim,
            ("Reviewed", None, false, None),
            (None, Some(report)),
        )
        .await?;
    let context = service.context(project, "octocat").await?;

    // Assert
    assert!(
        matches!(refused, Err(SyncError::Refused(Refusal::Invalid(_)))),
        "{refused:?}"
    );
    let record = finished.review.expect("the record of the review");
    assert_eq!(
        (record.lens, record.clean, record.task, record.at_ms),
        (Lens::Security, false, Some(1), harness.clock.now_ms())
    );
    assert_eq!(record.count(Severity::High), 1);
    assert_eq!(record.count(Severity::Medium), 1);
    let lenses: Vec<_> = context
        .reviews
        .iter()
        .map(|health| {
            (
                health.lens,
                health.due_at_ms.is_some(),
                health
                    .standing
                    .as_ref()
                    .map(|standing| standing.open.clone()),
            )
        })
        .collect();
    assert_eq!(
        lenses,
        [
            (Lens::Security, true, Some(vec![follow_up_task, 3])),
            (Lens::Docs, true, None),
        ],
        "the board lens is never listed, and a proposal's decision is open"
    );

    Ok(())
}

#[tokio::test]
async fn a_lens_that_is_off_and_never_reviewed_is_not_listed_and_a_reviewed_one_lists_without_a_due_time()
-> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let claim = hold_review(&harness, Lens::Design, 1).await?;
    harness
        .store
        .set_review_schedule(
            project,
            &Schedule {
                enabled: false,
                ..schedule(Lens::Design)
            },
            &octocat(),
            harness.clock.now_ms(),
        )
        .await?;
    harness
        .store
        .set_review_schedule(
            project,
            &Schedule {
                enabled: false,
                ..schedule(Lens::Delivery)
            },
            &octocat(),
            harness.clock.now_ms() + DAY_MS,
        )
        .await?;
    service
        .finish_reviewed(
            project,
            &octocat(),
            1,
            &claim,
            ("Reviewed", None, false, None),
            (None, Some(Report::default())),
        )
        .await?;

    // Act
    let context = service.context(project, "octocat").await?;

    // Assert
    let lenses: Vec<_> = context
        .reviews
        .iter()
        .map(|health| (health.lens, health.due_at_ms, health.standing.is_some()))
        .collect();
    assert_eq!(lenses, [(Lens::Design, None, true)]);

    Ok(())
}

#[tokio::test]
async fn a_claimed_review_is_finished_over_the_internal_api_with_its_report() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let service = &harness.service;
    let project = &harness.project;
    let claim = hold_review(&harness, Lens::Docs, 1).await?;
    let finish = |review| FinishTask {
        actor: actor(),
        claim_id: claim.clone(),
        criteria_met: None,
        outcome: None,
        review,
        result_url: None,
        summary: "Reviewed".to_owned(),
    };

    // Act
    let without = service.finish_claimed_task(project, 1, &finish(None)).await;
    let finished = service
        .finish_claimed_task(project, 1, &finish(Some(Report::default())))
        .await?;
    let records = harness.store.review_records(project, Lens::Docs, 5).await?;

    // Assert
    assert!(
        matches!(without, Err(SyncError::Refused(Refusal::Invalid(_)))),
        "{without:?}"
    );
    assert_eq!(finished.task.number, 1);
    assert_eq!(records.len(), 1);
    assert!(records[0].clean);

    Ok(())
}
