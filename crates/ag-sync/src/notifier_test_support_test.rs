//! A recording notifier for the sync unit suites and a sample notice.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

use ag_sync_types::human_input::{Kind, Level, When};
use async_trait::async_trait;

use super::{Notifier, NotifyFailure};
use crate::notice::{NoticeOutcome, NoticeProject, NoticeQuestion, NoticeTask, QuestionNotice};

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

/// A notifier that sends nothing. It records each notice and answers from a
/// script, `sent` once the script is empty.
#[derive(Default)]
pub(crate) struct RecordingNotifier {
    answers: Mutex<VecDeque<Result<NoticeOutcome, NotifyFailure>>>,
    sent: Mutex<Vec<QuestionNotice>>,
}

impl RecordingNotifier {
    /// Answers the next calls with `answers`, in order.
    pub(crate) fn answering(answers: Vec<Result<NoticeOutcome, NotifyFailure>>) -> Self {
        Self {
            answers: Mutex::new(answers.into()),
            sent: Mutex::new(Vec::new()),
        }
    }

    /// Returns every notice sent so far, in order.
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
}
