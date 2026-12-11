use super::test_support::{RecordingNotifier, sample_notice};
use super::{Notifier, NotifyFailure};
use crate::notice::NoticeOutcome;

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
