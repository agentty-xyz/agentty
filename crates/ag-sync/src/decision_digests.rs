//! The digests that tell a project's owner what agents decided, a part of the
//! question notifier ([`crate::question_notices::Worker`]). A digest is
//! recorded when it comes due, so that it covers every decision made until
//! then, and until that moment only its time is kept in memory: a restart
//! reads it from the decisions again. The decisions are read once more before
//! each call, so one that was replaced meanwhile is not told.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use ag_sync_types::limit::DECISION_DIGEST_LISTED;

use crate::clock::Clock;
use crate::domain::decision_record::{DecidedTask, DigestQuery};
use crate::domain::digest;
use crate::domain::notice::{DigestKey, DueNotice, NoticeChange, NoticeEnding};
use crate::domain::project::ProjectId;
use crate::domain::refusal::SyncError;
use crate::notice::{
    DecisionDigestNotice, NoticeDecision, NoticeOutcome, NoticeProject, NoticeTask,
};
use crate::notifier::Notifier;
use crate::question_notices::{Round, Worker, log_failure, retry_at};
use crate::store::Store;

/// How many due digests one read takes.
const PAGE: usize = 32;

/// Records and sends the digests of agents' decisions.
pub(crate) struct Digests {
    clock: Arc<dyn Clock>,
    /// When the next digest of each project comes due, by key, for the
    /// projects with a decision that no digest covers. No write marks that
    /// moment, so the worker reads the project again then.
    coming: Mutex<BTreeMap<String, u64>>,
    notifier: Arc<dyn Notifier>,
    store: Arc<dyn Store>,
}

impl Digests {
    /// Returns what records the digests of `store` and sends them through
    /// `notifier`.
    pub(crate) fn new(
        store: Arc<dyn Store>,
        clock: Arc<dyn Clock>,
        notifier: Arc<dyn Notifier>,
    ) -> Self {
        Self {
            clock,
            coming: Mutex::new(BTreeMap::new()),
            notifier,
            store,
        }
    }

    /// Returns whether the next digest of `project` came due since the project
    /// was last read.
    pub(crate) fn is_coming_due(&self, project: &ProjectId) -> bool {
        self.coming
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(project.key.as_str())
            .is_some_and(|at_ms| *at_ms <= self.clock.now_ms())
    }

    /// Returns when the next digest of any project comes due or is tried
    /// again, if one does.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) async fn next_at_ms(&self) -> Result<Option<u64>, SyncError> {
        let pending = self.store.due_decision_digests(u64::MAX, 1).await?;
        let coming = self
            .coming
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .min()
            .copied();

        Ok(pending
            .first()
            .map(|next| next.notice.due_at_ms)
            .into_iter()
            .chain(coming)
            .min())
    }

    /// Records the digest of the decisions of `project` that none covers yet,
    /// once it is due, and returns how many it recorded: 1 or 0. Before that
    /// it notes when the digest comes due.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) async fn record(&self, project: &ProjectId) -> Result<u64, SyncError> {
        let access = Worker::access(project);
        let now_ms = self.clock.now_ms();
        let digests = self.store.decision_digests(&access).await?;
        let query = DigestQuery {
            after_seq: digest::covered_through(&digests),
            limit: 1,
            through_seq: u64::MAX,
        };
        let uncovered = self.store.digest_decisions(&access, query).await?;
        let next = uncovered.listed.first().zip(uncovered.last_seq);
        let Some((first, through_seq)) = next else {
            self.note(project, None);

            return Ok(0);
        };
        let due_at_ms = digest::due_at_ms(&digests, first.decision.at_ms);
        if due_at_ms > now_ms {
            self.note(project, Some(due_at_ms));

            return Ok(0);
        }
        let key = DigestKey { through_seq };
        let new = self
            .store
            .insert_decision_digest(&access, key, due_at_ms, now_ms)
            .await?;
        self.note(project, None);

        Ok(u64::from(new))
    }

    /// Sends each digest that is due, a page at a time, and counts in `round`
    /// what became of it.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) async fn send_due(&self, round: &mut Round) -> Result<(), SyncError> {
        loop {
            let due = self
                .store
                .due_decision_digests(self.clock.now_ms(), PAGE)
                .await?;
            if due.is_empty() {
                return Ok(());
            }
            for digest in due {
                let change = self.deliver(&digest, round).await?;
                self.store
                    .change_decision_digest(
                        &Worker::access(&digest.project),
                        digest.notice.key,
                        change,
                        self.clock.now_ms(),
                    )
                    .await?;
            }
        }
    }

    /// Reads the decisions of the due digest again and returns what becomes
    /// of it: it is obsolete when none of them stands, is put off while the
    /// owner may not be told yet, and otherwise ends with the notifier's
    /// answer or is tried again later.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn deliver(
        &self,
        due: &DueNotice<DigestKey>,
        round: &mut Round,
    ) -> Result<NoticeChange, SyncError> {
        let key = due.notice.key;
        let access = Worker::access(&due.project);
        let digests = self.store.decision_digests(&access).await?;
        if let Some(due_at_ms) = digest::put_off_until_ms(&digests, key, self.clock.now_ms()) {
            round.deferred += 1;

            return Ok(NoticeChange::Defer { due_at_ms });
        }
        let Some(notice) = self.notice(due, digest::told_before(&digests, key)).await? else {
            round.obsolete += 1;

            return Ok(NoticeChange::End(NoticeEnding::Obsolete));
        };

        let attempt = due.notice.attempts + 1;
        let answer = self.notifier.send_decision_digest(&notice).await;
        log_failure("decision_digest", &notice.notice_id, attempt, answer);

        Ok(match (answer, retry_at(attempt, self.clock.now_ms())) {
            (Ok(outcome), _) => {
                if outcome == NoticeOutcome::Sent {
                    round.sent += 1;
                } else {
                    round.skipped += 1;
                }

                NoticeChange::End(NoticeEnding::Answered(outcome))
            }
            (Err(_), Some(due_at_ms)) => {
                round.retried += 1;

                NoticeChange::Retry { due_at_ms }
            }
            (Err(_), None) => {
                round.failed += 1;

                NoticeChange::End(NoticeEnding::Failed)
            }
        })
    }

    /// Returns the notice of the digest `due`, which lists the decisions after
    /// the one `told_seq`, or `None` when none of them stands.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn notice(
        &self,
        due: &DueNotice<DigestKey>,
        told_seq: u64,
    ) -> Result<Option<DecisionDigestNotice>, SyncError> {
        let access = Worker::access(&due.project);
        let query = DigestQuery {
            after_seq: told_seq,
            limit: DECISION_DIGEST_LISTED,
            through_seq: due.notice.key.through_seq,
        };
        let found = self.store.digest_decisions(&access, query).await?;
        let project = self
            .store
            .find_project(access.member, &due.project.key)
            .await?;
        let Some(project) = project.filter(|_| found.total > 0) else {
            return Ok(None);
        };
        let listed_count = u64::try_from(found.listed.len()).unwrap_or(u64::MAX);

        Ok(Some(DecisionDigestNotice {
            decisions: found.listed.into_iter().map(listed).collect(),
            notice_id: due.notice.key.id(&project.id.key),
            omitted: found.total.saturating_sub(listed_count),
            owner_github_id: due.project.owner,
            project: NoticeProject {
                key: project.id.key.as_str().to_owned(),
                name: project.name,
            },
            statement: DecisionDigestNotice::STATEMENT,
        }))
    }

    /// Keeps `due_at_ms` as when the next digest of `project` comes due, or
    /// that none does.
    fn note(&self, project: &ProjectId, due_at_ms: Option<u64>) {
        let mut coming = self.coming.lock().unwrap_or_else(PoisonError::into_inner);
        match due_at_ms {
            Some(at_ms) => coming.insert(project.key.as_str().to_owned(), at_ms),
            None => coming.remove(project.key.as_str()),
        };
    }
}

/// Returns `decided` as a digest lists it.
fn listed(decided: DecidedTask) -> NoticeDecision {
    let decision = decided.decision;

    NoticeDecision {
        choice: decision.choice,
        question: decision.question,
        reason: decision.reason.unwrap_or_default(),
        seq: decision.seq,
        session: decision.session,
        task: NoticeTask {
            number: decided.number,
            title: decided.title,
        },
        undo: decision.undo.unwrap_or_default(),
    }
}
