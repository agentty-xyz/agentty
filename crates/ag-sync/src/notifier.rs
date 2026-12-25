//! The notifier boundary: the calls that tell a task's creator that an
//! unanswered question is about to stop the work, a project's owner that Sync
//! closed a milestone, an account which of its claims stayed quiet, a
//! member that the date of a block that waits on them came, and a project's
//! owner what agents decided. The program that
//! embeds Sync chooses the adapter, and none is built when it configures no
//! destination. A failure names what went wrong and never a credential, the
//! answer, or any task text, because each failed attempt is logged with the
//! kind and the identifier of its notice.

use std::error::Error;
use std::fmt::{self, Display, Formatter};

use async_trait::async_trait;

use crate::notice::{
    DecisionDigestNotice, MilestoneClosedNotice, NoticeOutcome, QuestionNotice, QuietClaimsNotice,
    WaitNotice,
};

/// A port that delivers the notices Sync sends.
#[async_trait]
pub trait Notifier: Send + Sync {
    /// Returns what the delivery did with `notice`, which ends it.
    ///
    /// # Errors
    ///
    /// Returns [`NotifyFailure`] when the notice did not reach the delivery or
    /// was not answered with an outcome. Every failure is retried.
    async fn send(&self, notice: &QuestionNotice) -> Result<NoticeOutcome, NotifyFailure>;

    /// Returns what the delivery did with `notice`, which tells the owner of
    /// a project that Sync closed one of its milestones. It ends the notice.
    ///
    /// # Errors
    ///
    /// Returns [`NotifyFailure`] when the notice did not reach the delivery or
    /// was not answered with an outcome. Every failure is retried.
    async fn send_milestone_closed(
        &self,
        notice: &MilestoneClosedNotice,
    ) -> Result<NoticeOutcome, NotifyFailure>;

    /// Returns what the delivery did with `notice`, which tells an account
    /// which of its claims stayed quiet for days, in every project. It ends
    /// the notice for all of them, and every outcome, sent or not, counts as
    /// told: none of them is listed again in the same quiet. Only
    /// [`NoticeOutcome::Sent`] puts the account's next notice off by a day. The
    /// call can come again for a notice that was sent, after a failure, from
    /// another process, or after a crash, so a delivery sends once per
    /// [`QuietClaimsNotice::notice_id`]. One that does not send these answers
    /// [`NoticeOutcome::Unconfigured`], as this default does.
    ///
    /// # Errors
    ///
    /// Returns [`NotifyFailure`] when the notice did not reach the delivery or
    /// was not answered with an outcome. Every failure is retried.
    async fn send_quiet_claims(
        &self,
        _notice: &QuietClaimsNotice,
    ) -> Result<NoticeOutcome, NotifyFailure> {
        Ok(NoticeOutcome::Unconfigured)
    }

    /// Returns what the delivery did with `notice`, which tells a member that
    /// the date of a block that waits on them came. It ends the notice. The
    /// call can come again for a notice that was sent, from another process or
    /// after a crash, so a delivery sends once per
    /// [`WaitNotice::notice_id`]. One that does not send these answers
    /// [`NoticeOutcome::Unconfigured`], as this default does.
    ///
    /// # Errors
    ///
    /// Returns [`NotifyFailure`] when the notice did not reach the delivery or
    /// was not answered with an outcome. Every failure is retried.
    async fn send_wait(&self, _notice: &WaitNotice) -> Result<NoticeOutcome, NotifyFailure> {
        Ok(NoticeOutcome::Unconfigured)
    }

    /// Returns what the delivery did with `notice`, which tells the owner of
    /// a project what agents decided. It ends the notice, and every outcome,
    /// sent or not, counts as told: none of its decisions is listed again. The
    /// call can come again for a notice that was sent, from another process or
    /// after a crash, so a delivery sends once per
    /// [`DecisionDigestNotice::notice_id`]. One that does not send these
    /// answers [`NoticeOutcome::Unconfigured`], as this default does.
    ///
    /// # Errors
    ///
    /// Returns [`NotifyFailure`] when the notice did not reach the delivery or
    /// was not answered with an outcome. Every failure is retried, and the
    /// decisions of a digest that gave up join the next one.
    async fn send_decision_digest(
        &self,
        _notice: &DecisionDigestNotice,
    ) -> Result<NoticeOutcome, NotifyFailure> {
        Ok(NoticeOutcome::Unconfigured)
    }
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
