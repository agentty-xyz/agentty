//! The digests that tell a project's owner what agents decided.

use std::sync::Arc;
use std::time::Duration;

use ag_sync_types::decision_change::PersonAnswer;
use ag_sync_types::decision_record::{AgentDecision, DecisionRecord, DecisionSubject};
use ag_sync_types::human_input::{Forecast, Level};
use ag_sync_types::limit::{DECISION_DIGEST_INTERVAL_MS, DECISION_DIGEST_LISTED};

use super::{DELAY_MS, MINUTE_MS, TestResult, file, hold, required, worker};
use crate::clock::Clock;
use crate::domain::notice::{DigestKey, Notice, NoticeStatus};
use crate::notice::{
    DecisionDigestNotice, NoticeDecision, NoticeOutcome, NoticeProject, NoticeTask,
};
use crate::notifier::NotifyFailure;
use crate::notifier::test_support::{RecordingNotifier, Warnings, failure_lines};
use crate::question_notices::{MAX_ATTEMPTS, Round};
use crate::service::test_support::{Harness, octocat};
use crate::store::Store;

/// How long after its first decision a digest is due.
pub(super) const DAY_MS: u64 = DECISION_DIGEST_INTERVAL_MS;

/// The waits before each attempt of a digest that keeps failing.
const BACKOFFS_MS: [u64; 5] = [0, MINUTE_MS, 2 * MINUTE_MS, 4 * MINUTE_MS, 8 * MINUTE_MS];

/// Records the decision for `choice` on task `number` as its holder.
async fn decide(
    harness: &Harness,
    (number, claim_id): &(u64, String),
    choice: &str,
) -> TestResult<DecisionRecord> {
    let decision = AgentDecision {
        choice: choice.to_owned(),
        options: vec!["Postgres".to_owned(), "SQLite".to_owned()],
        reason: "One machine".to_owned(),
        subject: DecisionSubject::Question {
            question: "Which store?".to_owned(),
            topic: None,
        },
        undo: "Change the flag".to_owned(),
    };

    let recorded = harness
        .service
        .record_decision(
            &harness.project,
            &octocat(),
            *number,
            claim_id,
            (decision, None),
        )
        .await?;

    Ok(recorded.decision)
}

/// Releases the claim of a task [`hold`] filed, so that it never turns stale
/// and no notice of that joins the digests.
async fn release(harness: &Harness, (number, claim_id): &(u64, String)) -> TestResult {
    harness
        .service
        .release_task(&harness.project, &octocat(), *number, claim_id, None)
        .await?;

    Ok(())
}

/// Files `title`, decides a question of its own on it, and returns
/// the decision.
pub(super) async fn decided_task(harness: &Harness, title: &str) -> TestResult<DecisionRecord> {
    let held = hold(harness, title, &octocat()).await?;
    let decided = decide(harness, &held, "SQLite").await?;
    release(harness, &held).await?;

    Ok(decided)
}

/// Files `title` with a question an agent may decide, which its holder
/// settles, and returns the task's number and the decision.
async fn settled_task(harness: &Harness, title: &str) -> TestResult<(u64, DecisionRecord)> {
    let held = hold(harness, title, &octocat()).await?;
    let (number, claim_id) = &held;
    let number = *number;
    let forecast = Forecast {
        level: Level::Likely,
        ..required("Which store?")
    };
    harness
        .service
        .edit_task(
            &harness.project,
            &octocat(),
            number,
            (None, None, None),
            (Some(forecast), None),
            None,
        )
        .await?;
    let decision = AgentDecision {
        choice: "SQLite".to_owned(),
        options: vec!["Postgres".to_owned(), "SQLite".to_owned()],
        reason: "One machine".to_owned(),
        subject: DecisionSubject::Forecast,
        undo: "Change the flag".to_owned(),
    };
    let decided = harness
        .service
        .record_decision(
            &harness.project,
            &octocat(),
            number,
            claim_id,
            (decision, None),
        )
        .await?;
    release(harness, &held).await?;

    Ok((number, decided.decision))
}

/// Answers the question of task `number` as a person, which replaces what the
/// agent decided.
async fn answer(harness: &Harness, number: u64) -> TestResult {
    let answer = PersonAnswer {
        decision: None,
        session: None,
        text: "Postgres".to_owned(),
    };
    harness
        .service
        .record_input(&harness.project, number, &answer, &octocat())
        .await?;

    Ok(())
}

/// Returns every digest of the project, as the store keeps it.
pub(super) async fn digests_of(harness: &Harness) -> TestResult<Vec<Notice<DigestKey>>> {
    harness.store.decision_digests(&harness.project).await
}

/// Returns the `seq` of each decision `notice` lists.
fn seqs(notice: &DecisionDigestNotice) -> Vec<u64> {
    notice
        .decisions
        .iter()
        .map(|decision| decision.seq)
        .collect()
}

/// Returns the list of each digest that was sent, in order.
fn lists(notifier: &RecordingNotifier) -> Vec<Vec<u64>> {
    notifier.digests().iter().map(seqs).collect()
}

/// Returns the round that sent `sent` digests, of `inserted` new ones.
fn sending(inserted: u64, sent: u64) -> Round {
    Round {
        inserted,
        sent,
        ..Round::default()
    }
}

#[tokio::test]
async fn the_owner_reads_a_day_after_the_first_decision_what_agents_decided() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    let first = decided_task(&harness, "Pick a store").await?;
    let noted = worker.round().await;
    let pause = worker.pause(&noted).await;
    harness.clock.advance(DAY_MS - 1);
    let second = decided_task(&harness, "Pick a cache").await?;

    // Act
    let early = worker.round().await;
    harness.clock.advance(1);
    let due = worker.round().await;
    let after = worker.round().await;

    // Assert
    assert_eq!((noted, early), (Round::default(), Round::default()));
    assert_eq!(pause, Some(Duration::from_millis(DAY_MS)));
    assert_eq!(due, sending(1, 1));
    assert_eq!(after, Round::default());
    let key = DigestKey {
        through_seq: second.seq,
    };
    let listed = |decision: &DecisionRecord, number: u64, title: &str| NoticeDecision {
        choice: "SQLite".to_owned(),
        question: "Which store?".to_owned(),
        reason: "One machine".to_owned(),
        seq: decision.seq,
        session: decision.session.clone(),
        task: NoticeTask {
            number,
            title: title.to_owned(),
        },
        undo: "Change the flag".to_owned(),
    };
    assert_eq!(
        notifier.digests(),
        [DecisionDigestNotice {
            decisions: vec![
                listed(&first, 1, "Pick a store"),
                listed(&second, 2, "Pick a cache"),
            ],
            notice_id: key.id(&harness.project.project.key),
            omitted: 0,
            owner_github_id: octocat().github_id,
            project: NoticeProject {
                key: "acme".to_owned(),
                name: "Acme".to_owned(),
            },
            statement: "Agents decided these without asking a person. A person can change any of \
                        them, and the project's owner can make one a rule.",
        }]
    );
    let kept = digests_of(&harness).await?;
    assert_eq!(kept.len(), 1);
    assert_eq!(
        (kept[0].key, kept[0].status, kept[0].due_at_ms),
        (key, NoticeStatus::Sent, first.at_ms + DAY_MS)
    );

    Ok(())
}

#[tokio::test]
async fn a_project_gets_one_digest_a_day_and_none_when_agents_decided_nothing() -> TestResult {
    // Arrange: the first digest goes out a minute late, after a failure.
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::answering(vec![Err(
        NotifyFailure::TimedOut,
    )]));
    let worker = worker(&harness, &notifier);
    let first = decided_task(&harness, "Pick a store").await?;
    harness.clock.advance(DAY_MS);
    let failed = worker.round().await;
    let until_retry = worker.pause(&failed).await;
    let second = decided_task(&harness, "Pick a cache").await?;
    let waiting = worker.round().await;
    harness.clock.advance(MINUTE_MS);
    let sent = worker.round().await;

    // Act: a day after the second decision, then a day after the first digest.
    harness.clock.advance(DAY_MS - MINUTE_MS);
    let too_soon = worker.round().await;
    harness.clock.advance(MINUTE_MS);
    let next = worker.round().await;
    for _ in 0..3 {
        harness.clock.advance(DAY_MS);
        worker.round().await;
    }

    // Assert
    assert_eq!((failed.inserted, failed.retried), (1, 1));
    assert_eq!(until_retry, Some(Duration::from_millis(MINUTE_MS)));
    assert_eq!(waiting, Round::default());
    assert_eq!(sent, sending(0, 1));
    assert_eq!(too_soon, Round::default());
    assert_eq!(next, sending(1, 1));
    assert_eq!(
        lists(&notifier),
        [vec![first.seq], vec![first.seq], vec![second.seq]],
        "the quiet days after it send none"
    );

    Ok(())
}

#[tokio::test]
async fn a_digest_that_gave_up_is_undelivered_and_its_decisions_join_the_next() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::answering(
        (0..MAX_ATTEMPTS)
            .map(|_| Err(NotifyFailure::Status(503)))
            .collect(),
    ));
    let worker = worker(&harness, &notifier);
    let (_, first) = settled_task(&harness, "Pick a store").await?;
    harness.clock.advance(DAY_MS);
    let warnings = Warnings::capture();

    // Act
    let mut rounds = Vec::new();
    for backoff_ms in BACKOFFS_MS {
        harness.clock.advance(backoff_ms);
        rounds.push(worker.round().await);
    }
    let undelivered = harness.store.undelivered_notices(&harness.project).await?;
    harness.clock.advance(DAY_MS);
    let without_a_new_one = notifier.digests().len();
    worker.round().await;
    let (_, second) = settled_task(&harness, "Pick a cache").await?;
    harness.clock.advance(DAY_MS);
    worker.round().await;
    let cleared = harness.store.undelivered_notices(&harness.project).await?;

    // Assert
    let retried: Vec<u64> = rounds.iter().map(|round| round.retried).collect();
    assert_eq!(retried, [1, 1, 1, 1, 0]);
    assert_eq!(rounds[4].failed, 1);
    let key = DigestKey {
        through_seq: first.seq,
    };
    assert_eq!(
        warnings.lines(),
        failure_lines(
            "decision_digest",
            &key.id(&harness.project.project.key),
            "the delivery answered 503"
        )
    );
    assert_eq!((undelivered, cleared), (1, 0));
    assert_eq!(without_a_new_one, 5);
    let lists = lists(&notifier);
    assert_eq!(lists.len(), 6, "only the next decision starts a digest");
    assert_eq!(lists[5], [first.seq, second.seq]);

    Ok(())
}

#[tokio::test]
async fn every_answer_that_sent_nothing_counts_as_told() -> TestResult {
    for outcome in [
        NoticeOutcome::NoAddress,
        NoticeOutcome::OptedOut,
        NoticeOutcome::NotEligible,
        NoticeOutcome::Unconfigured,
    ] {
        // Arrange
        let harness = Harness::new().await?;
        let notifier = Arc::new(RecordingNotifier::answering(vec![Ok(outcome)]));
        let worker = worker(&harness, &notifier);
        let (_, first) = settled_task(&harness, "Pick a store").await?;
        harness.clock.advance(DAY_MS);

        // Act
        let skipped = worker.round().await;
        let (_, second) = settled_task(&harness, "Pick a cache").await?;
        harness.clock.advance(DAY_MS);
        worker.round().await;

        // Assert
        assert_eq!((skipped.skipped, skipped.sent), (1, 0), "{outcome:?}");
        assert_eq!(
            lists(&notifier),
            [vec![first.seq], vec![second.seq]],
            "{outcome:?}"
        );
        let kept = digests_of(&harness).await?;
        assert_eq!(kept[0].outcome, Some(outcome));
        assert_eq!(
            harness.store.undelivered_notices(&harness.project).await?,
            0
        );
    }

    Ok(())
}

#[tokio::test]
async fn a_decision_replaced_before_an_attempt_is_left_out_of_it() -> TestResult {
    // Arrange: the first attempt fails, and a person then answers #1.
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::answering(vec![Err(
        NotifyFailure::Unreachable,
    )]));
    let worker = worker(&harness, &notifier);
    let (replaced_task, replaced) = settled_task(&harness, "Pick a store").await?;
    let (_, kept) = settled_task(&harness, "Pick a cache").await?;
    harness.clock.advance(DAY_MS);
    worker.round().await;
    answer(&harness, replaced_task).await?;
    harness.clock.advance(MINUTE_MS);

    // Act
    worker.round().await;

    // Assert
    assert_eq!(
        lists(&notifier),
        [vec![replaced.seq, kept.seq], vec![kept.seq]]
    );
    let ids: Vec<String> = notifier
        .digests()
        .into_iter()
        .map(|digest| digest.notice_id)
        .collect();
    assert_eq!(ids[0], ids[1], "a retry keeps its identifier");

    Ok(())
}

#[tokio::test]
async fn a_digest_whose_decisions_were_all_replaced_ends_without_a_call() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::answering(vec![Err(
        NotifyFailure::Unreachable,
    )]));
    let worker = worker(&harness, &notifier);
    let (task, _) = settled_task(&harness, "Pick a store").await?;
    harness.clock.advance(DAY_MS);
    worker.round().await;
    answer(&harness, task).await?;
    harness.clock.advance(MINUTE_MS);

    // Act
    let round = worker.round().await;

    // Assert
    assert_eq!(
        round,
        Round {
            obsolete: 1,
            ..Round::default()
        }
    );
    assert_eq!(notifier.digests().len(), 1, "the failed attempt alone");
    assert_eq!(
        digests_of(&harness).await?[0].status,
        NoticeStatus::Obsolete
    );

    Ok(())
}

#[tokio::test]
async fn a_decision_replaced_before_a_digest_is_due_starts_none() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    let (task, _) = settled_task(&harness, "Pick a store").await?;
    worker.round().await;
    answer(&harness, task).await?;

    // Act
    worker.round().await;
    harness.clock.advance(DAY_MS);
    worker.round().await;

    // Assert
    assert_eq!(notifier.digests(), []);
    assert_eq!(digests_of(&harness).await?, []);

    Ok(())
}

#[tokio::test]
async fn a_long_list_holds_the_oldest_decisions_and_counts_the_rest() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    let held = hold(&harness, "Pick a store", &octocat()).await?;
    let mut decided = Vec::new();
    for _ in 0..DECISION_DIGEST_LISTED + 3 {
        decided.push(decide(&harness, &held, "SQLite").await?.seq);
    }
    release(&harness, &held).await?;
    harness.clock.advance(DAY_MS);

    // Act
    worker.round().await;
    harness.clock.advance(DAY_MS);
    worker.round().await;

    // Assert
    let digests = notifier.digests();
    assert_eq!(digests.len(), 1, "the counted ones are told too");
    assert_eq!(seqs(&digests[0]), decided[..DECISION_DIGEST_LISTED]);
    assert_eq!(digests[0].omitted, 3);

    Ok(())
}

#[tokio::test]
async fn a_worker_that_starts_late_sends_the_digest_it_missed() -> TestResult {
    // Arrange: no worker ran while the decision was made or came due.
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let decision = decided_task(&harness, "Pick a store").await?;
    harness.clock.advance(DAY_MS * 2);

    // Act
    let round = worker(&harness, &notifier).round().await;

    // Assert
    assert_eq!(
        (round.inserted, lists(&notifier)),
        (1, vec![vec![decision.seq]])
    );

    Ok(())
}

#[tokio::test]
async fn a_digest_another_process_recorded_at_the_same_time_waits_a_day() -> TestResult {
    // Arrange: two digests are pending at once, through one decision each.
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::answering(vec![Err(
        NotifyFailure::TimedOut,
    )]));
    let worker = worker(&harness, &notifier);
    let held = hold(&harness, "Pick a store", &octocat()).await?;
    let first = decide(&harness, &held, "SQLite").await?.seq;
    let second = decide(&harness, &held, "Postgres").await?.seq;
    release(&harness, &held).await?;
    let now_ms = harness.clock.now_ms();
    for through_seq in [first, second] {
        harness
            .store
            .insert_decision_digest(&harness.project, DigestKey { through_seq }, now_ms, now_ms)
            .await?;
    }

    // Act
    let racing = worker.round().await;
    harness.clock.advance(MINUTE_MS);
    let after_the_first = worker.round().await;
    harness.clock.advance(DAY_MS);
    worker.round().await;

    // Assert
    assert_eq!((racing.retried, racing.deferred), (1, 1));
    assert_eq!((after_the_first.sent, after_the_first.deferred), (1, 1));
    assert_eq!(
        lists(&notifier),
        [vec![first], vec![first], vec![second]],
        "no decision is told twice"
    );

    Ok(())
}

#[tokio::test]
async fn a_digest_recorded_late_behind_another_is_refused_and_tells_nothing_twice() -> TestResult {
    // Arrange: another process read the decisions before the second one was
    // made, and inserts its digest after the one that covers both.
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::answering(vec![Err(
        NotifyFailure::TimedOut,
    )]));
    let worker = worker(&harness, &notifier);
    let held = hold(&harness, "Pick a store", &octocat()).await?;
    let first = decide(&harness, &held, "SQLite").await?.seq;
    let second = decide(&harness, &held, "Postgres").await?.seq;
    release(&harness, &held).await?;
    harness.clock.advance(DAY_MS);
    let insert_late = || async {
        let now_ms = harness.clock.now_ms();
        let key = DigestKey { through_seq: first };

        harness
            .store
            .insert_decision_digest(&harness.project, key, now_ms, now_ms)
            .await
    };

    // Act
    let recorded = worker.round().await;
    let while_pending = insert_late().await?;
    let behind_pending = worker.round().await;
    harness.clock.advance(MINUTE_MS);
    let sent = worker.round().await;
    let after_sent = insert_late().await?;
    harness.clock.advance(DAY_MS);
    let a_day_later = worker.round().await;

    // Assert
    assert_eq!((recorded.inserted, recorded.retried), (1, 1));
    assert_eq!((while_pending, after_sent), (false, false));
    assert_eq!(behind_pending, Round::default());
    assert_eq!(sent, sending(0, 1));
    assert_eq!(a_day_later, Round::default());
    assert_eq!(
        lists(&notifier),
        [vec![first, second], vec![first, second]],
        "the failed attempt and its retry"
    );

    Ok(())
}

#[tokio::test]
async fn a_required_question_is_told_at_once_while_a_digest_waits() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    decided_task(&harness, "Pick a store").await?;
    file(&harness, "Pick model", Some(required("Which model?"))).await?;
    worker.round().await;
    harness.clock.advance(DELAY_MS);

    // Act
    let round = worker.round().await;

    // Assert
    assert_eq!(round, sending(0, 1));
    assert_eq!(notifier.sent().len(), 1);
    assert_eq!(notifier.sent()[0].question.what, "Which model?");
    assert_eq!(notifier.digests(), []);

    Ok(())
}
