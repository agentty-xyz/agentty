use async_trait::async_trait;

use super::test_support::{
    RecordingNotifier, sample_closure, sample_digest, sample_notice, sample_stale_claim,
    sample_wait,
};
use super::{Notifier, NotifyFailure};
use crate::notice::{MilestoneClosedNotice, NoticeOutcome, QuestionNotice, StaleClaimNotice};

/// A delivery that sends only the notices every delivery must.
struct RequiredOnly;

#[async_trait]
impl Notifier for RequiredOnly {
    async fn send(&self, _notice: &QuestionNotice) -> Result<NoticeOutcome, NotifyFailure> {
        Ok(NoticeOutcome::Sent)
    }

    async fn send_milestone_closed(
        &self,
        _notice: &MilestoneClosedNotice,
    ) -> Result<NoticeOutcome, NotifyFailure> {
        Ok(NoticeOutcome::Sent)
    }

    async fn send_stale_claim(
        &self,
        _notice: &StaleClaimNotice,
    ) -> Result<NoticeOutcome, NotifyFailure> {
        Ok(NoticeOutcome::Sent)
    }
}

#[test]
fn a_failure_names_what_went_wrong_and_nothing_of_the_notice() {
    // Arrange
    let cases = [
        (
            NotifyFailure::TimedOut,
            "the delivery did not answer in time",
        ),
        (
            NotifyFailure::Unreachable,
            "the delivery could not be reached",
        ),
        (NotifyFailure::Status(503), "the delivery answered 503"),
        (
            NotifyFailure::BadAnswer,
            "the delivery's answer is not an outcome",
        ),
    ];

    for (failure, expected) in cases {
        // Act
        let text = failure.to_string();

        // Assert
        assert_eq!(text, expected);
    }
}

#[tokio::test]
async fn the_recording_notifier_keeps_each_notice_and_follows_its_script() {
    // Arrange
    let notifier = RecordingNotifier::answering(vec![
        Err(NotifyFailure::TimedOut),
        Ok(NoticeOutcome::OptedOut),
    ]);
    let notice = sample_notice();

    // Act
    let first = notifier.send(&notice).await;
    let second = notifier.send(&notice).await;
    let third = notifier.send(&notice).await;

    // Assert
    assert_eq!(first, Err(NotifyFailure::TimedOut));
    assert_eq!(second, Ok(NoticeOutcome::OptedOut));
    assert_eq!(third, Ok(NoticeOutcome::Sent));
    assert_eq!(
        notifier.sent(),
        vec![notice.clone(), notice.clone(), notice]
    );
}

#[tokio::test]
async fn the_recording_notifier_keeps_each_closure_notice_apart_from_the_questions() {
    // Arrange
    let notifier = RecordingNotifier::answering(vec![Err(NotifyFailure::Unreachable)]);
    let closure = sample_closure();

    // Act
    let first = notifier.send_milestone_closed(&closure).await;
    let second = notifier.send_milestone_closed(&closure).await;

    // Assert
    assert_eq!(first, Err(NotifyFailure::Unreachable));
    assert_eq!(second, Ok(NoticeOutcome::Sent));
    assert_eq!(notifier.closures(), vec![closure.clone(), closure]);
    assert_eq!(notifier.sent(), vec![]);
}

#[tokio::test]
async fn the_recording_notifier_keeps_each_stale_claim_notice_apart_from_the_others() {
    // Arrange
    let notifier = RecordingNotifier::answering(vec![Err(NotifyFailure::Unreachable)]);
    let stale = sample_stale_claim();

    // Act
    let first = notifier.send_stale_claim(&stale).await;
    let second = notifier.send_stale_claim(&stale).await;

    // Assert
    assert_eq!(first, Err(NotifyFailure::Unreachable));
    assert_eq!(second, Ok(NoticeOutcome::Sent));
    assert_eq!(notifier.stale_claims(), vec![stale.clone(), stale]);
    assert_eq!(notifier.sent(), vec![]);
    assert_eq!(notifier.closures(), vec![]);
}

#[tokio::test]
async fn a_delivery_that_knows_no_wait_notice_and_no_digest_answers_unconfigured() {
    // Act
    let question = RequiredOnly.send(&sample_notice()).await;
    let closure = RequiredOnly.send_milestone_closed(&sample_closure()).await;
    let stale = RequiredOnly.send_stale_claim(&sample_stale_claim()).await;
    let wait = RequiredOnly.send_wait(&sample_wait()).await;
    let digest = RequiredOnly.send_decision_digest(&sample_digest()).await;

    // Assert
    assert_eq!(question, Ok(NoticeOutcome::Sent));
    assert_eq!(closure, Ok(NoticeOutcome::Sent));
    assert_eq!(stale, Ok(NoticeOutcome::Sent));
    assert_eq!(wait, Ok(NoticeOutcome::Unconfigured));
    assert_eq!(digest, Ok(NoticeOutcome::Unconfigured));
}

#[tokio::test]
async fn the_recording_notifier_keeps_each_wait_notice_apart_and_follows_its_script() {
    // Arrange
    let notifier = RecordingNotifier::answering(vec![Err(NotifyFailure::TimedOut)]);

    // Act
    let first = notifier.send_wait(&sample_wait()).await;
    let second = notifier.send_wait(&sample_wait()).await;

    // Assert
    assert_eq!(first, Err(NotifyFailure::TimedOut));
    assert_eq!(second, Ok(NoticeOutcome::Sent));
    assert_eq!(notifier.waits(), vec![sample_wait(), sample_wait()]);
    assert_eq!(notifier.sent(), vec![]);
}
