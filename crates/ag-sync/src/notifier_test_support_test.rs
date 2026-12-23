//! A recording notifier for the sync unit suites and a sample notice.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

use ag_sync_types::human_input::{Kind, Level, When};
use ag_sync_types::model::MilestoneStatus;
use async_trait::async_trait;

use super::{Notifier, NotifyFailure};
use crate::notice::{
    MilestoneClosedNotice, NoticeMilestone, NoticeOutcome, NoticeProject, NoticeQuestion,
    NoticeTask, QuestionNotice, StaleClaimNotice, WaitNotice,
};

/// Returns a notice about task 224 of the project `acme`.
pub(crate) fn sample_notice() -> QuestionNotice {
    QuestionNotice {
        blocks: 5,
        creator_github_id: 583_231,
        first_blocked: 224,
        notice_id: "7f0c5b3e-1111-4222-8333-944455556666".to_owned(),
        project: NoticeProject {
            key: "acme".to_owned(),
            name: "Acme".to_owned(),
        },
        question: NoticeQuestion {
            kind: Kind::Decision,
            level: Level::Required,
            what: "Which model do we ship?".to_owned(),
            when: When::BeforeStart,
        },
        runway: 1,
        task: NoticeTask {
            number: 224,
            title: "Pick the model".to_owned(),
        },
    }
}

/// Returns a notice that milestone 2 of the project `acme` closed.
pub(crate) fn sample_closure() -> MilestoneClosedNotice {
    MilestoneClosedNotice {
        milestone: NoticeMilestone {
            canceled: 1,
            closed_at_ms: 9_000,
            criteria_confirmed: false,
            done: 3,
            number: 2,
            status: MilestoneStatus::Done,
            title: "Ship it".to_owned(),
        },
        notice_id: "8a1d6c4f-2222-4333-9444-a55566667777".to_owned(),
        owner_github_id: 583_231,
        project: NoticeProject {
            key: "acme".to_owned(),
            name: "Acme".to_owned(),
        },
    }
}

/// Returns a notice that the claim on task 224 of the project `acme` went
/// stale.
pub(crate) fn sample_stale_claim() -> StaleClaimNotice {
    StaleClaimNotice {
        claimed_at_ms: 1_000,
        holder_github_id: 583_231,
        last_activity_at_ms: 2_000,
        merged_pull_request: None,
        notice_id: "9b2e7d5a-3333-4444-a555-b66677778888".to_owned(),
        project: NoticeProject {
            key: "acme".to_owned(),
            name: "Acme".to_owned(),
        },
        release_not_before_ms: None,
        reminder: false,
        stale_after_ms: 14_400_000,
        task: NoticeTask {
            number: 224,
            title: "Pick the model".to_owned(),
        },
    }
}

/// Returns a notice that the date of task 7's block, which waits on a member
/// of the project `acme`, came.
pub(crate) fn sample_wait() -> WaitNotice {
    WaitNotice {
        check_at_ms: 9_000,
        notice_id: "9b2e7d50-3333-4444-a555-b66677778888".to_owned(),
        project: NoticeProject {
            key: "acme".to_owned(),
            name: "Acme".to_owned(),
        },
        reason: "the review".to_owned(),
        recipient_github_id: 480_938,
        task: NoticeTask {
            number: 7,
            title: "Merge the stack".to_owned(),
        },
    }
}

/// A notifier that sends nothing. It records each notice and answers from a
/// script, `sent` once the script is empty.
#[derive(Default)]
pub(crate) struct RecordingNotifier {
    answers: Mutex<VecDeque<Result<NoticeOutcome, NotifyFailure>>>,
    closures: Mutex<Vec<MilestoneClosedNotice>>,
    sent: Mutex<Vec<QuestionNotice>>,
    stale: Mutex<Vec<StaleClaimNotice>>,
    waits: Mutex<Vec<WaitNotice>>,
}

impl RecordingNotifier {
    /// Answers the next calls with `answers`, in order.
    pub(crate) fn answering(answers: Vec<Result<NoticeOutcome, NotifyFailure>>) -> Self {
        Self {
            answers: Mutex::new(answers.into()),
            closures: Mutex::new(Vec::new()),
            sent: Mutex::new(Vec::new()),
            stale: Mutex::new(Vec::new()),
            waits: Mutex::new(Vec::new()),
        }
    }

    /// Returns every wait notice sent so far, in order.
    pub(crate) fn waits(&self) -> Vec<WaitNotice> {
        self.waits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Returns every milestone-closed notice sent so far, in order.
    pub(crate) fn closures(&self) -> Vec<MilestoneClosedNotice> {
        self.closures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Returns every stale-claim notice sent so far, in order.
    pub(crate) fn stale_claims(&self) -> Vec<StaleClaimNotice> {
        self.stale
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Returns every question notice sent so far, in order.
    pub(crate) fn sent(&self) -> Vec<QuestionNotice> {
        self.sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl Notifier for RecordingNotifier {
    async fn send(&self, notice: &QuestionNotice) -> Result<NoticeOutcome, NotifyFailure> {
        self.sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(notice.clone());

        self.answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .unwrap_or(Ok(NoticeOutcome::Sent))
    }

    async fn send_milestone_closed(
        &self,
        notice: &MilestoneClosedNotice,
    ) -> Result<NoticeOutcome, NotifyFailure> {
        self.closures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(notice.clone());

        self.answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .unwrap_or(Ok(NoticeOutcome::Sent))
    }

    async fn send_stale_claim(
        &self,
        notice: &StaleClaimNotice,
    ) -> Result<NoticeOutcome, NotifyFailure> {
        self.stale
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(notice.clone());

        self.answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .unwrap_or(Ok(NoticeOutcome::Sent))
    }

    async fn send_wait(&self, notice: &WaitNotice) -> Result<NoticeOutcome, NotifyFailure> {
        self.waits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(notice.clone());

        self.answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .unwrap_or(Ok(NoticeOutcome::Sent))
    }
}
