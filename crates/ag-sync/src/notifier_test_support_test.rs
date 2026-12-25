//! A recording notifier for the sync unit suites and a sample notice.

use std::collections::VecDeque;
use std::io::{self, Write};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use ag_sync_types::human_input::{Kind, Level, When};
use ag_sync_types::model::MilestoneStatus;
use async_trait::async_trait;
use tracing::Dispatch;
use tracing::subscriber::{DefaultGuard, NoSubscriber};

use super::{Notifier, NotifyFailure};
use crate::notice::{
    DecisionDigestNotice, MilestoneClosedNotice, NoticeClaim, NoticeDecision, NoticeMilestone,
    NoticeOutcome, NoticeProject, NoticeQuestion, NoticeTask, QuestionNotice, QuietClaimsNotice,
    WaitNotice,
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

/// Returns a notice that the claim on task 224 of the project `acme` stayed
/// quiet.
pub(crate) fn sample_quiet_claims() -> QuietClaimsNotice {
    QuietClaimsNotice {
        claims: vec![NoticeClaim {
            claimed_at_ms: 1_000,
            merged_pull_request: None,
            project: NoticeProject {
                key: "acme".to_owned(),
                name: "Acme".to_owned(),
            },
            quiet_since_ms: 2_000,
            release_not_before_ms: None,
            task: NoticeTask {
                number: 224,
                title: "Pick the model".to_owned(),
            },
        }],
        holder_github_id: 583_231,
        notice_id: "9b2e7d5a-3333-4444-a555-b66677778888".to_owned(),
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

/// Returns a digest of the one decision an agent made in the project `acme`.
pub(crate) fn sample_digest() -> DecisionDigestNotice {
    DecisionDigestNotice {
        decisions: vec![NoticeDecision {
            choice: "SQLite".to_owned(),
            question: "Which store?".to_owned(),
            reason: "One machine".to_owned(),
            seq: 12,
            session: Some("api".to_owned()),
            task: NoticeTask {
                number: 7,
                title: "Pick a store".to_owned(),
            },
            undo: "Change the flag".to_owned(),
        }],
        notice_id: "0c3f8e61-4444-4555-b666-c77788889999".to_owned(),
        omitted: 0,
        owner_github_id: 583_231,
        project: NoticeProject {
            key: "acme".to_owned(),
            name: "Acme".to_owned(),
        },
        statement: DecisionDigestNotice::STATEMENT,
    }
}

/// A notifier that sends nothing. It records each notice and answers from a
/// script, `sent` once the script is empty.
#[derive(Default)]
pub(crate) struct RecordingNotifier {
    answers: Mutex<VecDeque<Result<NoticeOutcome, NotifyFailure>>>,
    closures: Mutex<Vec<MilestoneClosedNotice>>,
    digests: Mutex<Vec<DecisionDigestNotice>>,
    quiet_claims: Mutex<Vec<QuietClaimsNotice>>,
    sent: Mutex<Vec<QuestionNotice>>,
    waits: Mutex<Vec<WaitNotice>>,
}

impl RecordingNotifier {
    /// Answers the next calls with `answers`, in order.
    pub(crate) fn answering(answers: Vec<Result<NoticeOutcome, NotifyFailure>>) -> Self {
        Self {
            answers: Mutex::new(answers.into()),
            closures: Mutex::new(Vec::new()),
            digests: Mutex::new(Vec::new()),
            quiet_claims: Mutex::new(Vec::new()),
            sent: Mutex::new(Vec::new()),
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

    /// Returns every decision digest sent so far, in order.
    pub(crate) fn digests(&self) -> Vec<DecisionDigestNotice> {
        self.digests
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

    /// Returns every quiet-claims notice sent so far, in order.
    pub(crate) fn quiet_claims(&self) -> Vec<QuietClaimsNotice> {
        self.quiet_claims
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

    async fn send_quiet_claims(
        &self,
        notice: &QuietClaimsNotice,
    ) -> Result<NoticeOutcome, NotifyFailure> {
        self.quiet_claims
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(notice.clone());

        self.answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .unwrap_or(Ok(NoticeOutcome::Sent))
    }

    async fn send_decision_digest(
        &self,
        notice: &DecisionDigestNotice,
    ) -> Result<NoticeOutcome, NotifyFailure> {
        self.digests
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

/// A second dispatcher that lives as long as the test process. While only one
/// is registered, a log line first reached on a thread without a subscriber is
/// switched off for every thread, and a capture on another thread misses it.
static SECOND_DISPATCH: LazyLock<Dispatch> = LazyLock::new(|| Dispatch::new(NoSubscriber::new()));

/// What a subscriber wrote, shared with the test that reads it.
#[derive(Clone, Default)]
struct Written(Arc<Mutex<Vec<u8>>>);

impl Write for Written {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The warnings logged on this thread since [`Self::capture`], until it drops.
pub(crate) struct Warnings {
    written: Written,
    _guard: DefaultGuard,
}

impl Warnings {
    /// Starts capturing the warnings and errors of this thread.
    pub(crate) fn capture() -> Self {
        LazyLock::force(&SECOND_DISPATCH);
        let written = Written::default();
        let writer = written.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .with_target(false)
            .with_writer(move || writer.clone())
            .without_time()
            .finish();

        Self {
            written,
            _guard: tracing::subscriber::set_default(subscriber),
        }
    }

    /// Returns every whole line captured so far, in order.
    pub(crate) fn lines(&self) -> Vec<String> {
        let written = self
            .written
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);

        String::from_utf8_lossy(&written)
            .lines()
            .map(|line| line.trim().to_owned())
            .collect()
    }
}

/// Returns the whole lines that a notice of `kind` logs when each of its five
/// attempts fails with `failure`.
pub(crate) fn failure_lines(kind: &str, notice_id: &str, failure: &str) -> Vec<String> {
    [
        (1, "retried"),
        (2, "retried"),
        (3, "retried"),
        (4, "retried"),
        (5, "failed"),
    ]
    .into_iter()
    .map(|(attempt, outcome)| {
        format!(
            "WARN notice not sent kind=\"{kind}\" notice_id=\"{notice_id}\" attempt={attempt} \
             failure={failure} outcome=\"{outcome}\""
        )
    })
    .collect()
}
