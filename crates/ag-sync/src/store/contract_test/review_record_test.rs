//! Finishing a review: the record it leaves by severity with its follow-ups
//! and what stays open, a clean lens recorded too, the findings that must
//! follow the review up, the proposals that become the owner's decisions, and
//! the daily record of the board lens.

use ag_sync_types::health::{BoardHealth, HealthLevel};
use ag_sync_types::human_input::{Kind, Level, When};
use ag_sync_types::model::{EventKind, MilestoneStatus, TaskKind};
use ag_sync_types::review::{
    Commit, Finding, Lens, Outcome as Found, Proposal, ProposalKind, Report, ReviewRecord,
    Schedule, Severity,
};

use super::support_test::{
    TestResult, admin, at, cancellation, claim, create_tasks, key, new_milestone, new_task_in,
    owned, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::related::Filed;
use crate::domain::review::{Outcome, Request, Standing};
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, TaskStatus};
use crate::service::test_support::{hubot, octocat};
use crate::store::{ClosedTask, NewTask, Store};

/// One day, in milliseconds.
const DAY_MS: u64 = 24 * 60 * 60 * 1_000;

/// The project's owner's account, which creates the decisions.
const OWNER_LOGIN: &str = "octocat";

/// Returns the enabled schedule of `lens` that files in milestone 1 every 14
/// days.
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

/// Returns the request that files a review, and for the board lens records
/// `board`.
fn request(board: Option<BoardHealth>) -> Request {
    Request {
        board,
        brief: "Scope and delta".to_owned(),
        since_ms: 0,
        since_seq: 0,
    }
}

/// Seeds the project with milestones 1 and 2, keeps the schedule of `lens`
/// with milestone 1 as its home, and files its review at `now_ms`.
pub(crate) async fn seed_review(store: &dyn Store, lens: Lens, now_ms: u64) -> TestResult {
    seed(store).await?;
    store
        .create_milestone(&key()?, new_milestone("Docs")?)
        .await?;
    store
        .set_review_schedule(&key()?, &schedule(lens), &octocat(), TEST_NOW_MS)
        .await?;
    file(store, lens, now_ms).await
}

/// Files the review of `lens` at `now_ms`, which must file one.
async fn file(store: &dyn Store, lens: Lens, now_ms: u64) -> TestResult {
    let filed = store
        .file_due_review(&key()?, lens, &request(None), now_ms)
        .await?;
    if matches!(filed, Outcome::Filed(_)) {
        return Ok(());
    }

    Err(SyncError::Internal(
        format!("expected a filed review, got {filed:?}").into(),
    ))
}

/// Has `hubot` hold task `number` with the claim `clm_<number>`.
pub(crate) async fn hold(store: &dyn Store, number: u64) -> TestResult {
    store
        .claim_task(
            &key()?,
            number,
            claim(hubot(), &format!("clm_{number}"), at(0), false)?,
        )
        .await?;

    Ok(())
}

/// Has `hubot`, holding review `review`, file the task titled `title` in
/// milestone `milestone` as a follow-up of it, and returns its number.
async fn follow_up(store: &dyn Store, review: u64, title: &str, milestone: u64) -> TestResult<u64> {
    let created = store
        .create_task(
            &key()?,
            NewTask {
                creator: hubot(),
                follows_up: Some(review),
                ..new_task_in(title, milestone)?
            },
        )
        .await?;

    Ok(created.value.task.number)
}

/// Finishes task `number`, held by `hubot`, with `finish` at `at_ms`.
async fn finish_with(
    store: &dyn Store,
    number: u64,
    finish: Finish,
    at_ms: u64,
) -> TestResult<ClosedTask> {
    store
        .finish_task(
            &key()?,
            number,
            SecretHash::of(&format!("clm_{number}")),
            &hubot(),
            finish,
            at_ms,
        )
        .await
}

/// Finishes review `number` with `report` at `at_ms`.
pub(crate) async fn finish_review(
    store: &dyn Store,
    number: u64,
    report: Report,
    at_ms: u64,
) -> TestResult<ClosedTask> {
    finish_with(
        store,
        number,
        Finish::new("Reviewed", None)?.with_review(Some(report)),
        at_ms,
    )
    .await
}

/// Returns the finding with `severity` and `title` whose outcome is `outcome`.
fn found(severity: Severity, title: &str, outcome: Found) -> Finding {
    Finding {
        outcome,
        severity,
        title: title.to_owned(),
    }
}

/// Returns the number of events the project's log holds.
async fn events(store: &dyn Store) -> TestResult<u64> {
    Ok(store.changes(&key()?, 0, 1).await?.latest_seq)
}

/// Returns the latest `limit` records of `lens`.
async fn records(store: &dyn Store, lens: Lens, limit: usize) -> TestResult<Vec<ReviewRecord>> {
    store.review_records(&key()?, lens, limit).await
}

/// Returns what `result` refused with, which must be an invalid request.
fn refusal<Value: std::fmt::Debug>(result: TestResult<Value>) -> TestResult<String> {
    match result {
        Err(SyncError::Refused(Refusal::Invalid(text))) => Ok(text),
        other => Err(SyncError::Internal(
            format!("expected an invalid request, got {other:?}").into(),
        )),
    }
}

pub(crate) async fn finishing_a_review_stores_its_findings_by_severity_with_follow_ups_and_still_open(
    store: &dyn Store,
) -> TestResult {
    // Arrange: a first review that files two follow-ups and finds nothing else.
    seed_review(store, Lens::Security, TEST_NOW_MS).await?;
    hold(store, 1).await?;
    let parser = follow_up(store, 1, "Patch the parser", 1).await?;
    let keys = follow_up(store, 1, "Rotate the keys", 1).await?;
    let first = Report {
        commits: vec![Commit {
            commit: "4ba12ca42".to_owned(),
            repository: "octocat/hello".to_owned(),
        }],
        findings: vec![
            found(
                Severity::High,
                "An advisory affects the parser",
                Found::Filed(parser),
            ),
            found(Severity::Low, "Keys are old", Found::Filed(keys)),
        ],
        proposals: Vec::new(),
    };
    let before = events(store).await?;

    // Act
    let closed = finish_review(store, 1, first.clone(), TEST_NOW_MS + 1).await?;
    let log = store.changes(&key()?, before, 10).await?.events;
    let after_first = records(store, Lens::Security, 10).await?;

    // Assert: the record keeps severities, commits, and the tasks, and the
    // finish logs the record just before the task's end.
    assert_eq!(closed.entry.task.status, TaskStatus::Done);
    assert_eq!(
        after_first,
        [ReviewRecord {
            at_ms: TEST_NOW_MS + 1,
            board: None,
            clean: false,
            commits: first.commits.clone(),
            findings: first.findings.clone(),
            lens: Lens::Security,
            still_open: Vec::new(),
            task: Some(1),
        }]
    );
    assert_eq!(
        log.iter()
            .map(|event| (event.kind, event.task))
            .collect::<Vec<_>>(),
        [
            (EventKind::ReviewRecorded, Some(1)),
            (EventKind::TaskFinished, Some(1)),
        ]
    );
    assert_eq!(log[0].body.as_deref(), Some("security"));
    assert_eq!(log[0].actor, "hubot");

    // Arrange: the Rotate task is done, and a second review reports one new
    // finding and leaves the parser's one unreported.
    hold(store, keys).await?;
    finish_with(store, keys, Finish::new("Rotated", None)?, TEST_NOW_MS + 2).await?;
    file(store, Lens::Security, TEST_NOW_MS + 15 * DAY_MS).await?;
    let second_review = 4;
    hold(store, second_review).await?;
    let docs = follow_up(store, second_review, "Pin the build image", 1).await?;

    // Act
    finish_review(
        store,
        second_review,
        Report {
            findings: vec![found(
                Severity::Medium,
                "The build image floats",
                Found::Filed(docs),
            )],
            ..Report::default()
        },
        TEST_NOW_MS + 16 * DAY_MS,
    )
    .await?;
    let kept = records(store, Lens::Security, 10).await?;
    let latest_only = records(store, Lens::Security, 1).await?;
    let standing = store.review_standing(&key()?).await?;
    let other_lens = records(store, Lens::Docs, 10).await?;

    // Assert: newest first, what stays open is computed from the earlier
    // record minus the done task, and the standing counts what is still open.
    assert_eq!(kept.len(), 2);
    assert_eq!(kept[0].still_open, [parser]);
    assert_eq!(kept[0].task, Some(second_review));
    assert_eq!(kept[0].count(Severity::Medium), 1);
    assert_eq!(kept[1], after_first[0]);
    assert_eq!(latest_only, kept[..1]);
    assert_eq!(
        standing,
        [Standing {
            latest: kept[0].clone(),
            lens: Lens::Security,
            open: vec![parser, docs],
        }]
    );
    assert_eq!(other_lens, Vec::new());
    assert!(matches!(
        store
            .review_records(&owned("elsewhere", 7)?, Lens::Security, 1)
            .await,
        Err(SyncError::Refused(Refusal::ProjectNotFound))
    ));

    Ok(())
}

pub(crate) async fn a_review_that_found_nothing_is_recorded_clean(store: &dyn Store) -> TestResult {
    // Arrange
    seed_review(store, Lens::Docs, TEST_NOW_MS).await?;
    hold(store, 1).await?;

    store
        .set_review_schedule(&key()?, &schedule(Lens::Board), &octocat(), TEST_NOW_MS)
        .await?;

    // Act
    finish_review(store, 1, Report::default(), TEST_NOW_MS + 5).await?;
    store
        .file_due_review(
            &key()?,
            Lens::Board,
            &request(Some(BoardHealth::default())),
            TEST_NOW_MS + 6,
        )
        .await?;
    let kept = records(store, Lens::Docs, 10).await?;
    let standing = store.review_standing(&key()?).await?;

    // Assert
    assert_eq!(
        kept,
        [ReviewRecord {
            at_ms: TEST_NOW_MS + 5,
            board: None,
            clean: true,
            commits: Vec::new(),
            findings: Vec::new(),
            lens: Lens::Docs,
            still_open: Vec::new(),
            task: Some(1),
        }]
    );
    // The standing lists each lens's latest record in the order of the
    // lenses, whatever order they were recorded in.
    assert_eq!(
        standing
            .iter()
            .map(|standing| standing.lens)
            .collect::<Vec<_>>(),
        [Lens::Board, Lens::Docs]
    );
    assert!(standing[1].latest.clean);
    assert_eq!(standing[1].open, Vec::<u64>::new());

    Ok(())
}

pub(crate) async fn a_filed_finding_must_follow_up_the_review_and_not_be_canceled_or_nothing_is_finished(
    store: &dyn Store,
) -> TestResult {
    // Arrange: a review, a task that follows nothing up, one that follows
    // it up and is canceled, and one that follows it up and is open.
    seed_review(store, Lens::Structure, TEST_NOW_MS).await?;
    create_tasks(store, &["Unrelated"]).await?;
    hold(store, 1).await?;
    let dropped = follow_up(store, 1, "Dropped follow-up", 1).await?;
    let open = follow_up(store, 1, "Open follow-up", 1).await?;
    store
        .cancel_task(&key()?, dropped, &cancellation(), &admin(), TEST_NOW_MS + 1)
        .await?;
    let before = events(store).await?;
    let filed = |task: u64| Report {
        findings: vec![found(Severity::Low, "A finding", Found::Filed(task))],
        ..Report::default()
    };

    // Act
    let unrelated = refusal(finish_review(store, 1, filed(2), TEST_NOW_MS + 2).await)?;
    let canceled = refusal(finish_review(store, 1, filed(dropped), TEST_NOW_MS + 2).await)?;
    let missing = refusal(finish_review(store, 1, filed(99), TEST_NOW_MS + 2).await)?;
    let without =
        refusal(finish_with(store, 1, Finish::new("Reviewed", None)?, TEST_NOW_MS + 2).await)?;
    let with_pull = refusal(
        finish_with(
            store,
            1,
            Finish::new("Reviewed", Some("https://github.com/octocat/hello/pull/3"))?
                .with_review(Some(Report::default())),
            TEST_NOW_MS + 2,
        )
        .await,
    )?;
    let after = events(store).await?;
    let review = store.task(&key()?, 1, None).await?.entry.task;
    let kept = records(store, Lens::Structure, 10).await?;
    let accepted = finish_review(store, 1, filed(open), TEST_NOW_MS + 3).await;

    // Assert
    for text in [&unrelated, &canceled, &missing] {
        assert!(
            text.starts_with("review.findings: finding 1 is filed as #")
                && text.contains("must follow up review #1 and be open or done"),
            "{text}"
        );
    }
    assert!(
        without.starts_with("review must be set to finish review #1"),
        "{without}"
    );
    assert!(
        with_pull.starts_with("result_url names a pull request"),
        "{with_pull}"
    );
    assert_eq!(after, before, "a refused finish appends nothing");
    assert_eq!((review.status, kept), (TaskStatus::Open, Vec::new()));
    assert_eq!(accepted?.entry.task.status, TaskStatus::Done);

    Ok(())
}

pub(crate) async fn a_finding_fixed_during_its_review_counts_by_severity_and_not_as_still_open(
    store: &dyn Store,
) -> TestResult {
    // Arrange: a review that filed two findings, one of them fixed before the
    // review finishes.
    seed_review(store, Lens::Docs, TEST_NOW_MS).await?;
    hold(store, 1).await?;
    let fixed = follow_up(store, 1, "Correct the setup guide", 1).await?;
    let open = follow_up(store, 1, "Name the new flag", 1).await?;
    hold(store, fixed).await?;
    finish_with(store, fixed, Finish::new("Fixed", None)?, TEST_NOW_MS + 1).await?;
    let report = Report {
        findings: vec![
            found(Severity::High, "The guide is wrong", Found::Filed(fixed)),
            found(Severity::Low, "A flag is missing", Found::Filed(open)),
        ],
        ..Report::default()
    };

    // Act
    finish_review(store, 1, report.clone(), TEST_NOW_MS + 2).await?;
    let first = records(store, Lens::Docs, 1).await?;
    let standing = store.review_standing(&key()?).await?;
    file(store, Lens::Docs, TEST_NOW_MS + 15 * DAY_MS).await?;
    hold(store, 4).await?;
    finish_review(store, 4, Report::default(), TEST_NOW_MS + 16 * DAY_MS).await?;
    let second = records(store, Lens::Docs, 1).await?;

    // Assert: the record keeps both findings by severity, while the standing
    // and the next review's record leave out the fixed one.
    assert_eq!(first[0].findings, report.findings);
    assert_eq!(
        Severity::ALL.map(|severity| first[0].count(severity)),
        [1, 0, 1]
    );
    assert!(!first[0].clean);
    assert_eq!(first[0].still_open, Vec::<u64>::new());
    assert_eq!(standing[0].open, [open]);
    assert_eq!(second[0].still_open, [open]);

    Ok(())
}

pub(crate) async fn a_still_open_finding_names_an_open_task_of_the_project(
    store: &dyn Store,
) -> TestResult {
    // Arrange: a review, an open task, and a done one.
    seed_review(store, Lens::Design, TEST_NOW_MS).await?;
    create_tasks(store, &["Still open", "Done"]).await?;
    hold(store, 3).await?;
    finish_with(store, 3, Finish::new("Done", None)?, TEST_NOW_MS + 1).await?;
    hold(store, 1).await?;
    let still = |task: u64| Report {
        findings: vec![found(
            Severity::Medium,
            "Not fixed yet",
            Found::StillOpen(task),
        )],
        ..Report::default()
    };

    // Act
    let closed = refusal(finish_review(store, 1, still(3), TEST_NOW_MS + 2).await)?;
    let missing = refusal(finish_review(store, 1, still(99), TEST_NOW_MS + 2).await)?;
    let accepted = finish_review(store, 1, still(2), TEST_NOW_MS + 3).await?;
    let kept = records(store, Lens::Design, 10).await?;

    // Assert
    for text in [&closed, &missing] {
        assert!(
            text.starts_with("review.findings: finding 1 is still open as #")
                && text.contains("must be an open task of this project"),
            "{text}"
        );
    }
    assert_eq!(accepted.entry.task.status, TaskStatus::Done);
    assert_eq!(
        kept[0].findings,
        [found(
            Severity::Medium,
            "Not fixed yet",
            Found::StillOpen(2)
        )]
    );
    assert_eq!(kept[0].still_open, Vec::<u64>::new());

    Ok(())
}

pub(crate) async fn a_proposal_becomes_the_owners_required_decision_in_the_milestone_it_concerns(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_review(store, Lens::Design, TEST_NOW_MS).await?;
    hold(store, 1).await?;
    let proposal = |kind: ProposalKind, milestone: Option<u64>, title: &str| Proposal {
        kind,
        milestone,
        severity: Severity::High,
        text: format!("Why {title}"),
        title: title.to_owned(),
    };
    let report = Report {
        proposals: vec![
            proposal(ProposalKind::NewMilestone, None, "Split the platform out"),
            proposal(ProposalKind::Cancel, Some(2), "Cancel the docs milestone"),
        ],
        ..Report::default()
    };

    // Act
    let closed = finish_review(store, 1, report, TEST_NOW_MS + 1).await?;
    let new_milestone_decision = store.task(&key()?, 2, None).await?;
    let cancel_decision = store.task(&key()?, 3, None).await?;
    let kept = records(store, Lens::Design, 10).await?;
    let log = store.changes(&key()?, 0, 100).await?.events;

    // Assert
    assert_eq!(closed.entry.task.status, TaskStatus::Done);
    for (view, milestone, title, brief) in [
        (
            &new_milestone_decision,
            1,
            "Split the platform out",
            "Proposed by review #1 of the design lens: new milestone.\n\nWhy Split the platform \
             out",
        ),
        (
            &cancel_decision,
            2,
            "Cancel the docs milestone",
            "Proposed by review #1 of the design lens: cancel.\n\nWhy Cancel the docs milestone",
        ),
    ] {
        let task = &view.entry.task;
        assert_eq!(task.kind, TaskKind::Checkpoint);
        assert_eq!(task.status, TaskStatus::Open);
        assert_eq!(
            (task.title.as_str(), task.brief.as_str(), task.milestone),
            (title, brief, milestone)
        );
        assert_eq!(task.follows_up, Some(1));
        assert_eq!(
            (task.created_by.as_str(), task.created_by_github_id),
            (OWNER_LOGIN, Some(octocat().github_id))
        );
        let input = task.human_input.as_ref().ok_or(Refusal::ProjectNotFound)?;
        assert_eq!(
            (input.level, input.kind, input.when, input.topic),
            (
                Level::Required,
                Some(Kind::Decision),
                Some(When::BeforeStart),
                None
            )
        );
        assert!(
            input
                .what
                .as_deref()
                .is_some_and(|what| what.starts_with("Decide whether to")),
            "{input:?}"
        );
    }
    assert_eq!(
        kept[0].findings,
        [
            found(Severity::High, "Split the platform out", Found::Proposed(2)),
            found(
                Severity::High,
                "Cancel the docs milestone",
                Found::Proposed(3)
            ),
        ]
    );
    assert!(!kept[0].clean);
    let created: Vec<(Option<u64>, &str, Option<&str>)> = log
        .iter()
        .filter(|event| event.kind == EventKind::TaskCreated && event.task > Some(1))
        .map(|event| (event.task, event.actor.as_str(), event.session.as_deref()))
        .collect();
    assert_eq!(
        created,
        [
            (Some(2), OWNER_LOGIN, Some("review schedule")),
            (Some(3), OWNER_LOGIN, Some("review schedule")),
        ]
    );

    Ok(())
}

pub(crate) async fn a_proposal_on_a_milestone_that_is_missing_or_closed_is_refused_and_nothing_changes(
    store: &dyn Store,
) -> TestResult {
    // Arrange: a review, and milestone 2 closed.
    seed_review(store, Lens::Design, TEST_NOW_MS).await?;
    hold(store, 1).await?;
    store
        .close_milestone(
            &key()?,
            2,
            (MilestoneStatus::Canceled, None),
            &octocat(),
            TEST_NOW_MS,
        )
        .await?;
    let before = events(store).await?;
    let concerning = |milestone: u64| Report {
        proposals: vec![Proposal {
            kind: ProposalKind::Priority,
            milestone: Some(milestone),
            severity: Severity::Low,
            text: "Raise it".to_owned(),
            title: "Raise the priority".to_owned(),
        }],
        ..Report::default()
    };

    // Act
    let closed = refusal(finish_review(store, 1, concerning(2), TEST_NOW_MS + 1).await)?;
    let missing = refusal(finish_review(store, 1, concerning(9), TEST_NOW_MS + 1).await)?;
    let after = events(store).await?;
    let review = store.task(&key()?, 1, None).await?.entry.task;
    let kept = records(store, Lens::Design, 10).await?;

    // Assert
    assert!(closed.contains("milestone"), "{closed}");
    assert!(missing.contains("milestone"), "{missing}");
    assert_eq!(after, before);
    assert_eq!((review.status, kept), (TaskStatus::Open, Vec::new()));

    Ok(())
}

pub(crate) async fn the_board_lens_keeps_a_daily_record_of_how_the_board_reads(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    store
        .set_review_schedule(&key()?, &schedule(Lens::Board), &octocat(), TEST_NOW_MS)
        .await?;
    let health = |stale_claims: u64| BoardHealth {
        level: HealthLevel::Watch,
        stale_claims,
        ..BoardHealth::default()
    };
    let before = events(store).await?;

    // Act
    let first = store
        .file_due_review(&key()?, Lens::Board, &request(Some(health(2))), TEST_NOW_MS)
        .await?;
    let not_due = store
        .file_due_review(&key()?, Lens::Board, &request(Some(health(9))), TEST_NOW_MS)
        .await?;
    let tomorrow = TEST_NOW_MS + 14 * DAY_MS;
    let second = store
        .file_due_review(&key()?, Lens::Board, &request(Some(health(3))), tomorrow)
        .await?;
    let unread = store
        .file_due_review(&key()?, Lens::Board, &request(None), tomorrow + 14 * DAY_MS)
        .await?;
    let kept = records(store, Lens::Board, 10).await?;
    let standing = store.review_standing(&key()?).await?;
    let after = events(store).await?;

    // Assert: each due day keeps one record, a day that is not due and a
    // round that could not read the board keep none, and no task or event
    // is made for it.
    assert_eq!(
        (first, not_due, second, unread),
        (
            Outcome::Computed,
            Outcome::NotDue,
            Outcome::Computed,
            Outcome::Computed
        )
    );
    assert_eq!(
        kept,
        [
            ReviewRecord::of_board(health(3), tomorrow),
            ReviewRecord::of_board(health(2), TEST_NOW_MS),
        ]
    );
    assert_eq!(kept[0].task, None);
    assert_eq!(
        standing,
        [Standing {
            latest: kept[0].clone(),
            lens: Lens::Board,
            open: Vec::new(),
        }]
    );
    assert_eq!(after, before, "a board record appends no event");
    assert!(matches!(
        store.task(&key()?, 1, None).await,
        Err(SyncError::Refused(Refusal::TaskNotFound(1)))
    ));

    Ok(())
}

pub(crate) async fn a_finding_reported_as_still_open_adds_no_task_and_stays_in_the_standing(
    store: &dyn Store,
) -> TestResult {
    // Arrange: a review that filed one finding, and a second review of the
    // lens that finds it again.
    seed_review(store, Lens::Security, TEST_NOW_MS).await?;
    hold(store, 1).await?;
    let parser = follow_up(store, 1, "Patch the parser", 1).await?;
    finish_review(
        store,
        1,
        Report {
            findings: vec![found(
                Severity::High,
                "Parser advisory",
                Found::Filed(parser),
            )],
            ..Report::default()
        },
        TEST_NOW_MS + 1,
    )
    .await?;
    file(store, Lens::Security, TEST_NOW_MS + 15 * DAY_MS).await?;
    hold(store, 3).await?;
    let before = store.overview(&key()?, 0, 0, at(0)).await?.open.len();

    // Act
    finish_review(
        store,
        3,
        Report {
            findings: vec![found(
                Severity::High,
                "Parser advisory",
                Found::StillOpen(parser),
            )],
            ..Report::default()
        },
        TEST_NOW_MS + 16 * DAY_MS,
    )
    .await?;
    let open = store.overview(&key()?, 0, 0, at(0)).await?.open.len();
    let standing = store.review_standing(&key()?).await?;

    // Assert: only the review itself left the open tasks, and the finding
    // stays counted as open.
    assert_eq!(open, before - 1);
    assert_eq!(standing[0].open, [parser]);
    assert_eq!(standing[0].latest.findings.len(), 1);
    assert_eq!(standing[0].latest.still_open, Vec::<u64>::new());

    Ok(())
}

pub(crate) async fn the_tasks_earlier_reviews_filed_are_listed_with_their_lens_state_and_severity(
    store: &dyn Store,
) -> TestResult {
    // Arrange: a security review that filed a task, which a second finding
    // canceled, a docs review still open whose task is filed but not recorded,
    // and a plain task that follows up no review.
    const MODEL: &str = "test-model@1";
    seed_review(store, Lens::Security, TEST_NOW_MS).await?;
    store
        .set_review_schedule(&key()?, &schedule(Lens::Docs), &octocat(), TEST_NOW_MS)
        .await?;
    file(store, Lens::Docs, TEST_NOW_MS).await?;
    hold(store, 1).await?;
    let parser = follow_up(store, 1, "Patch the parser", 1).await?;
    let keys = follow_up(store, 1, "Rotate the keys", 1).await?;
    finish_review(
        store,
        1,
        Report {
            findings: vec![
                found(Severity::High, "Parser advisory", Found::Filed(parser)),
                found(Severity::Low, "Keys are old", Found::Filed(keys)),
            ],
            ..Report::default()
        },
        TEST_NOW_MS + 1,
    )
    .await?;
    store
        .cancel_task(&key()?, keys, &cancellation(), &admin(), TEST_NOW_MS + 2)
        .await?;
    hold(store, 2).await?;
    let readme = follow_up(store, 2, "Fix the readme", 1).await?;
    create_tasks(store, &["Plain task"]).await?;
    let pending = store
        .pending_embeddings(MODEL, None, 100)
        .await?
        .into_iter()
        .find(|pending| pending.position.number == parser)
        .ok_or_else(|| SyncError::Internal("the task is not waiting for a vector".into()))?;
    assert!(store.store_embedding(&pending, MODEL, &[0.6, 0.8]).await?);

    // Act
    let of_model = store.review_found(&key()?, Some(MODEL)).await?;
    let of_none = store.review_found(&key()?, None).await?;
    let nowhere = store.review_found(&owned("nowhere", 7)?, Some(MODEL)).await;

    // Assert
    let filed = |number, lens, severity, status, summary: &str, title: &str, vector| Filed {
        lens,
        number,
        severity,
        status,
        summary: summary.to_owned(),
        title: title.to_owned(),
        vector,
    };
    assert_eq!(
        of_model.found,
        [
            filed(
                parser,
                Lens::Security,
                Some(Severity::High),
                TaskStatus::Open,
                "",
                "Patch the parser",
                Some(vec![0.6, 0.8]),
            ),
            filed(
                keys,
                Lens::Security,
                Some(Severity::Low),
                TaskStatus::Canceled,
                "Abandoned on purpose",
                "Rotate the keys",
                None,
            ),
            filed(
                readme,
                Lens::Docs,
                None,
                TaskStatus::Open,
                "",
                "Fix the readme",
                None,
            ),
        ]
    );
    assert_eq!(of_model.reviews.iter().copied().collect::<Vec<_>>(), [1, 2]);
    assert_eq!(of_none.found[0].vector, None);
    assert_eq!(of_none.found.len(), 3);
    assert!(
        matches!(nowhere, Err(SyncError::Refused(Refusal::ProjectNotFound))),
        "{nowhere:?}"
    );

    Ok(())
}
