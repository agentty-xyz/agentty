//! Usage: one report per task, account, and source, replaced whole by the
//! source's next one, taken whatever the task's state or claim, and never an
//! event or a claim's activity.

use ag_sync_types::limit::{USAGE_CLOCK_SKEW_MS, USAGE_SOURCES_MAX};
use ag_sync_types::model::Actor;
use ag_sync_types::usage::{Basis, Figures, SourceUsage, Totals, UsageReport};
use futures_util::future::join_all;

use super::invitation_test::{admit, as_member};
use super::support_test::{
    STRANGER, TestResult, at, cancellation, claim, create_tasks, hold_first_task, key, owned, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::account::Account;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, TaskStatus};
use crate::domain::usage::UsageChange;
use crate::service::test_support::{hubot, octocat};
use crate::store::Store;

/// Returns a report of `source` that states `input_tokens` alone.
pub(crate) fn tokens(source: &str, input_tokens: u64) -> UsageReport {
    UsageReport {
        as_of_ms: None,
        basis: None,
        figures: Figures {
            input_tokens: Some(input_tokens),
            ..Figures::default()
        },
        label: None,
        measured_by: None,
        model: None,
        source: source.to_owned(),
    }
}

/// Returns a report of `source` that states every field.
pub(crate) fn full(source: &str) -> UsageReport {
    UsageReport {
        as_of_ms: Some(TEST_NOW_MS),
        basis: Some(Basis::Estimated),
        figures: Figures {
            active_seconds: Some(1),
            cached_input_tokens: Some(0),
            cpu_seconds: Some(2),
            input_tokens: Some(1_000_000_000_000),
            memory_gb_seconds: Some(1_000_000_000),
            output_tokens: Some(4),
        },
        label: Some("build".to_owned()),
        measured_by: Some("counter-1.2_x".to_owned()),
        model: Some("vendor/large:4@x[1m]".to_owned()),
        source: source.to_owned(),
    }
}

/// Reports `report` on task `number` as `account` at `at_ms`.
async fn send(
    store: &dyn Store,
    number: u64,
    account: &Account,
    report: UsageReport,
    at_ms: u64,
) -> Result<UsageChange, SyncError> {
    let project = as_member(account.github_id)?;

    store
        .report_usage(&project, number, report, account, at_ms)
        .await
}

/// Returns the account, the source, and the input tokens of each of
/// `sources`, in order.
fn rows(sources: &[SourceUsage]) -> Vec<(&str, &str, Option<u64>)> {
    sources
        .iter()
        .map(|usage| {
            (
                usage.reporter.github_login.as_str(),
                usage.report.source.as_str(),
                usage.report.figures.input_tokens,
            )
        })
        .collect()
}

/// Returns whether `outcome` is the refusal `refusal`.
fn refused<Value>(outcome: &Result<Value, SyncError>, refusal: &Refusal) -> bool {
    matches!(outcome, Err(SyncError::Refused(found)) if found == refusal)
}

/// Returns the message of an `Invalid` or `LimitReached` refusal, or nothing.
fn message<Value>(outcome: &Result<Value, SyncError>) -> &str {
    match outcome {
        Err(SyncError::Refused(Refusal::Invalid(text) | Refusal::LimitReached(text))) => text,
        _ => "",
    }
}

/// Seeds the project with tasks 1 and 2 and makes `hubot` a member.
async fn shared(store: &dyn Store) -> TestResult {
    seed(store).await?;
    create_tasks(store, &["One", "Two"]).await?;

    admit(store, &[STRANGER], 1).await
}

pub(crate) async fn a_repeated_report_of_a_source_replaces_all_of_its_row(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    shared(store).await?;
    let empty = store.task_usage(&key()?, 1).await?;

    // Act
    let first = send(store, 1, &octocat(), full("run-1"), TEST_NOW_MS).await?;
    let after_first = store.task_usage(&key()?, 1).await?;
    let same = send(store, 1, &octocat(), full("run-1"), TEST_NOW_MS + 1).await?;
    let last = send(store, 1, &octocat(), tokens("run-1", 7), TEST_NOW_MS + 2).await?;
    let after_last = store.task_usage(&key()?, 1).await?;

    // Assert: the last report leaves out every other figure and field, so they
    // are unknown again.
    let row = |report: UsageReport, reported_at_ms| SourceUsage {
        report,
        reported_at_ms,
        reporter: Actor {
            github_id: octocat().github_id,
            github_login: octocat().github_login,
        },
    };
    assert_eq!(empty, []);
    assert_eq!(first.earlier, None);
    assert_eq!(first.stored, Some(row(full("run-1"), TEST_NOW_MS)));
    assert_eq!(after_first, [row(full("run-1"), TEST_NOW_MS)]);
    assert_eq!(first.sources, after_first);
    assert_eq!(same.earlier, first.stored);
    assert_eq!(
        Totals::of(&same.sources),
        Totals::of(&first.sources),
        "a repeated report adds nothing"
    );
    assert_eq!(last.earlier, Some(row(full("run-1"), TEST_NOW_MS + 1)));
    assert_eq!(after_last, [row(tokens("run-1", 7), TEST_NOW_MS + 2)]);
    assert_eq!(last.sources, after_last);

    Ok(())
}

pub(crate) async fn another_accounts_row_and_sources_that_share_a_label_stay(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    shared(store).await?;
    let labeled = |source: &str, input| UsageReport {
        label: Some("build".to_owned()),
        ..tokens(source, input)
    };
    send(store, 1, &hubot(), labeled("run-1", 10), TEST_NOW_MS).await?;
    send(store, 1, &octocat(), labeled("run-2", 20), TEST_NOW_MS).await?;
    send(store, 1, &octocat(), labeled("run-1", 30), TEST_NOW_MS).await?;
    send(store, 1, &octocat(), labeled("Run-1", 40), TEST_NOW_MS).await?;
    send(store, 2, &octocat(), labeled("run-1", 50), TEST_NOW_MS).await?;

    // Act
    let change = send(store, 1, &octocat(), labeled("run-1", 31), TEST_NOW_MS).await?;
    let read = store.task_usage(&as_member(STRANGER)?, 1).await?;
    let other = store.task_usage(&key()?, 2).await?;

    // Assert: by account, then by source in byte order.
    let mut expected = vec![
        ("octocat", "Run-1", Some(40)),
        ("octocat", "run-1", Some(31)),
        ("octocat", "run-2", Some(20)),
    ];
    let at_end = octocat().github_id < hubot().github_id;
    expected.insert(
        if at_end { expected.len() } else { 0 },
        ("hubot", "run-1", Some(10)),
    );
    assert_eq!(rows(&read), expected);
    assert_eq!(change.sources, read);
    assert_eq!(rows(&other), [("octocat", "run-1", Some(50))]);

    Ok(())
}

pub(crate) async fn a_report_is_taken_whatever_the_state_or_the_claim_of_the_task(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    shared(store).await?;
    let mut taken = Vec::new();

    // Act: unclaimed, held by another account, taken over, done, and, on the
    // other task, canceled.
    taken.push(send(store, 1, &hubot(), tokens("run-1", 1), TEST_NOW_MS).await?);
    for (claim_id, takeover) in [("clm_1", false), ("clm_2", true)] {
        store
            .claim_task(&key()?, 1, claim(octocat(), claim_id, at(0), takeover)?)
            .await?;
        taken.push(send(store, 1, &hubot(), tokens("run-1", 2), TEST_NOW_MS).await?);
    }
    store
        .finish_task(
            &key()?,
            1,
            SecretHash::of("clm_2"),
            &octocat(),
            Finish::new("Done", None)?,
            TEST_NOW_MS,
        )
        .await?;
    taken.push(send(store, 1, &hubot(), tokens("run-1", 3), TEST_NOW_MS).await?);
    store
        .cancel_task(&key()?, 2, &cancellation(), &octocat(), TEST_NOW_MS)
        .await?;
    taken.push(send(store, 2, &hubot(), tokens("run-1", 4), TEST_NOW_MS).await?);
    let done = store.task_usage(&key()?, 1).await?;
    let canceled = store.task_usage(&key()?, 2).await?;

    // Assert
    assert!(taken.iter().all(|change| change.stored.is_some()));
    assert_eq!(rows(&done), [("hubot", "run-1", Some(3))]);
    assert_eq!(rows(&canceled), [("hubot", "run-1", Some(4))]);
    let statuses = [
        store.task(&key()?, 1, None).await?.entry.task.status,
        store.task(&key()?, 2, None).await?.entry.task.status,
    ];
    assert_eq!(statuses, [TaskStatus::Done, TaskStatus::Canceled]);

    Ok(())
}

pub(crate) async fn simultaneous_reports_of_one_source_leave_the_later_one(
    store: &dyn Store,
) -> TestResult {
    // Arrange: each source gets two reports at once, the older one first in
    // one and last in the other.
    shared(store).await?;
    let counted = |source: &str, as_of_ms: u64| UsageReport {
        as_of_ms: Some(as_of_ms),
        ..tokens(source, as_of_ms)
    };

    for (source, first, second) in [("run-1", 100, 200), ("run-2", 200, 100)] {
        // Act
        let account = octocat();
        let (left, right) = tokio::join!(
            send(store, 1, &account, counted(source, first), TEST_NOW_MS),
            send(store, 1, &account, counted(source, second), TEST_NOW_MS),
        );

        // Assert: whichever arrived first, the older one is either replaced or
        // refused, and the later one is always taken.
        let (older, later) = if first < second {
            (left, right)
        } else {
            (right, left)
        };
        assert!(later.is_ok(), "{later:?}");
        assert!(
            older.is_ok() || message(&older).contains("must not be before 200"),
            "{older:?}"
        );
    }
    assert_eq!(
        rows(&store.task_usage(&key()?, 1).await?),
        [
            ("octocat", "run-1", Some(200)),
            ("octocat", "run-2", Some(200))
        ]
    );

    Ok(())
}

pub(crate) async fn a_report_and_a_removal_append_no_event_and_leave_the_claim_as_it_was(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    hold_first_task(store).await?;
    let view = store.task(&key()?, 1, None).await?;
    let changes = store.changes(&key()?, 0, 100).await?;
    let heads = store.project_heads().await?;

    // Act
    send(
        store,
        1,
        &octocat(),
        tokens("run-1", 1),
        TEST_NOW_MS + 60_000,
    )
    .await?;
    let reported = store.task(&key()?, 1, None).await?;
    store
        .remove_usage(&key()?, 1, (octocat().github_id, "run-1"))
        .await?;

    // Assert
    assert_eq!(reported, view);
    assert_eq!(store.task(&key()?, 1, None).await?, view);
    assert_eq!(store.changes(&key()?, 0, 100).await?, changes);
    assert_eq!(store.project_heads().await?, heads);

    Ok(())
}

pub(crate) async fn the_fifty_first_source_of_an_account_on_a_task_is_refused(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    shared(store).await?;
    send(store, 1, &hubot(), tokens("run-0", 1), TEST_NOW_MS).await?;
    for number in 0..USAGE_SOURCES_MAX {
        send(
            store,
            1,
            &octocat(),
            tokens(&format!("run-{number}"), 1),
            TEST_NOW_MS,
        )
        .await?;
    }

    // Act
    let extra = send(store, 1, &octocat(), tokens("run-50", 1), TEST_NOW_MS).await;
    let known = send(store, 1, &octocat(), tokens("run-7", 2), TEST_NOW_MS).await;
    let other_account = send(store, 1, &hubot(), tokens("run-50", 1), TEST_NOW_MS).await;
    let other_task = send(store, 2, &octocat(), tokens("run-50", 1), TEST_NOW_MS).await;
    store
        .remove_usage(&key()?, 1, (octocat().github_id, "run-0"))
        .await?;
    let after_removal = send(store, 1, &octocat(), tokens("run-50", 1), TEST_NOW_MS).await;

    // Assert
    assert!(
        matches!(&extra, Err(SyncError::Refused(Refusal::LimitReached(text))) if text.contains("50 sources")),
        "{extra:?}"
    );
    for taken in [known, other_account, other_task, after_removal] {
        assert!(taken.is_ok(), "{taken:?}");
    }
    assert_eq!(
        store.task_usage(&key()?, 1).await?.len(),
        USAGE_SOURCES_MAX + 2
    );

    Ok(())
}

pub(crate) async fn simultaneous_reports_of_new_sources_keep_to_the_limit(
    store: &dyn Store,
) -> TestResult {
    // Arrange: the account has one source short of its limit on the task, and
    // four new sources report at once.
    shared(store).await?;
    let account = octocat();
    for number in 0..USAGE_SOURCES_MAX - 1 {
        let report = tokens(&format!("run-{number}"), 1);
        send(store, 1, &account, report, TEST_NOW_MS).await?;
    }

    // Act
    let reported = join_all((0..4).map(|number| {
        let report = tokens(&format!("racing-{number}"), 1);
        send(store, 1, &account, report, TEST_NOW_MS)
    }))
    .await;

    // Assert
    let stored = reported.iter().filter(|outcome| outcome.is_ok()).count();
    assert_eq!(stored, 1, "{reported:?}");
    assert!(
        reported
            .iter()
            .all(|outcome| outcome.is_ok() || message(outcome).contains("50 sources")),
        "{reported:?}"
    );
    assert_eq!(store.task_usage(&key()?, 1).await?.len(), USAGE_SOURCES_MAX);

    Ok(())
}

pub(crate) async fn an_account_removes_its_own_report_and_the_owner_anyones(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    shared(store).await?;
    let member = as_member(STRANGER)?;
    for account in [octocat(), hubot()] {
        for source in ["run-1", "run-2"] {
            send(store, 1, &account, tokens(source, 5), TEST_NOW_MS).await?;
        }
    }
    let own = octocat().github_id;

    // Act
    let forbidden = store.remove_usage(&member, 1, (own, "run-1")).await;
    let forbidden_guess = store.remove_usage(&member, 1, (own, "run-9")).await;
    let removed = store.remove_usage(&member, 1, (STRANGER, "run-1")).await?;
    let again = store.remove_usage(&member, 1, (STRANGER, "run-1")).await?;
    store
        .remove_member(&key()?, STRANGER, &octocat(), TEST_NOW_MS)
        .await?;
    let after_leaving = store.task_usage(&key()?, 1).await?;
    let by_owner = store.remove_usage(&key()?, 1, (STRANGER, "run-2")).await?;

    // Assert
    assert!(refused(&forbidden, &Refusal::NotOwner));
    assert!(refused(&forbidden_guess, &Refusal::NotOwner));
    assert_eq!(
        removed
            .earlier
            .map(|usage| (usage.reporter.github_id, usage.report)),
        Some((STRANGER, tokens("run-1", 5)))
    );
    assert_eq!(removed.stored, None);
    assert_eq!(again.earlier, None);
    assert_eq!(again.sources, removed.sources);
    assert_eq!(
        after_leaving, removed.sources,
        "a departed member's report stays"
    );
    assert_eq!(after_leaving.len(), 3);
    assert_eq!(
        rows(&by_owner.sources),
        [("octocat", "run-1", Some(5)), ("octocat", "run-2", Some(5))]
    );
    assert_eq!(store.task_usage(&key()?, 1).await?, by_owner.sources);

    Ok(())
}

pub(crate) async fn a_refused_report_changes_nothing(store: &dyn Store) -> TestResult {
    // Arrange
    shared(store).await?;
    let counted = |as_of_ms| UsageReport {
        as_of_ms: Some(as_of_ms),
        ..tokens("run-1", as_of_ms)
    };
    send(store, 1, &octocat(), counted(500), TEST_NOW_MS).await?;
    let before = store.task_usage(&key()?, 1).await?;

    // Act
    let older = send(store, 1, &octocat(), counted(499), TEST_NOW_MS).await;
    let ahead = send(
        store,
        1,
        &octocat(),
        UsageReport {
            as_of_ms: Some(TEST_NOW_MS + USAGE_CLOCK_SKEW_MS + 1),
            ..tokens("run-1", 1)
        },
        TEST_NOW_MS,
    )
    .await;
    let path = send(store, 1, &octocat(), tokens("/run", 1), TEST_NOW_MS).await;

    // Assert
    assert!(message(&older).starts_with("as_of_ms"), "{older:?}");
    assert!(message(&ahead).starts_with("as_of_ms"), "{ahead:?}");
    assert!(message(&path).starts_with("source"), "{path:?}");
    assert_eq!(store.task_usage(&key()?, 1).await?, before);

    Ok(())
}

pub(crate) async fn usage_needs_a_task_of_the_project_and_a_member_asking(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One"]).await?;
    let outsider = as_member(STRANGER)?;
    let missing = owned("missing", octocat().github_id)?;

    for (project, number, refusal) in [
        (key()?, 9, Refusal::TaskNotFound(9)),
        (outsider, 1, Refusal::ProjectNotFound),
        (missing, 1, Refusal::ProjectNotFound),
    ] {
        // Act
        let reported = store
            .report_usage(
                &project,
                number,
                tokens("run-1", 1),
                &octocat(),
                TEST_NOW_MS,
            )
            .await;
        let removed = store
            .remove_usage(&project, number, (project.member, "run-1"))
            .await;
        let read = store.task_usage(&project, number).await;

        // Assert
        assert!(refused(&reported, &refusal), "{reported:?}");
        assert!(refused(&removed, &refusal), "{removed:?}");
        assert!(refused(&read, &refusal), "{read:?}");
    }

    Ok(())
}
