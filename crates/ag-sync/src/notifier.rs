//! The notifier boundary: the call that tells a task's creator that an
//! unanswered question is about to stop the work. The program that embeds
//! Sync chooses the adapter, and none is built when it configures no
//! destination. A failure names what went wrong and never a credential, the
//! answer, or any task text, because failures are logged.

use std::error::Error;
use std::fmt::{self, Display, Formatter};

use async_trait::async_trait;

use crate::notice::{NoticeOutcome, QuestionNotice};

/// A port that delivers a question notice.
#[async_trait]
pub trait Notifier: Send + Sync {
    /// Returns what the delivery did with `notice`, which ends it.
    ///
    /// # Errors
    ///
    /// Returns [`NotifyFailure`] when the notice did not reach the delivery or
    /// was not answered with an outcome. Every failure is retried.
    async fn send(&self, notice: &QuestionNotice) -> Result<NoticeOutcome, NotifyFailure>;
}

/// A call that ended no notice: it is tried again.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NotifyFailure {
    /// The delivery did not answer within the timeout.
    TimedOut,
    /// The delivery could not be reached.
    Unreachable,
    /// The delivery answered a status other than `200`, a redirect included.
    Status(u16),
    /// The answer was cut off, was too long, or was not an outcome.
    BadAnswer,
}

impl Display for NotifyFailure {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::TimedOut => formatter.write_str("the delivery did not answer in time"),
            Self::Unreachable => formatter.write_str("the delivery could not be reached"),
            Self::Status(status) => write!(formatter, "the delivery answered {status}"),
            Self::BadAnswer => formatter.write_str("the delivery's answer is not an outcome"),
        }
    }
}

impl Error for NotifyFailure {}

#[cfg(test)]
#[path = "notifier_test_support_test.rs"]
pub(crate) mod test_support;

#[cfg(test)]
#[path = "notifier_test.rs"]
mod tests;
