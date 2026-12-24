//! The recorded decisions of the in-memory store's ledger, which the SQLite
//! store runs its operations over too, and what settles its tasks' forecasts.

use ag_sync_types::decision_record::{
    AgentDecision, DecisionBasis, DecisionRecord, Kept, Planned, RuleDraft, stays_settled,
};
use ag_sync_types::model::{EventKind, HumanInput, HumanInputRecorded};

use crate::domain::account::Account;
use crate::domain::decision_record::{
    self, DecidedTask, DecisionQuery, RecentDecisions, RecentQuery,
};
use crate::domain::earlier_decision::{Compared, EarlierQuery};
use crate::domain::event::Subject;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::embedding::{PendingDecision, Position};
use crate::store::memory::Ledger;

/// A recorded decision with what may change beside its text.
#[derive(Clone)]
pub(super) struct KeptDecision {
    /// The vector of its question, with the model that made it.
    pub(super) embedding: Option<(String, Vec<f32>)>,
    /// The decision.
    pub(super) record: DecisionRecord,
}

impl KeptDecision {
    /// Returns whether it is a rule that was neither replaced nor revoked.
    fn is_live_rule(&self) -> bool {
        self.record.basis == DecisionBasis::Rule && self.record.ended_seq.is_none()
    }

    /// Returns the vector of its question, if `model` made it.
    fn vector_of(&self, model: &str) -> Option<&[f32]> {
        self.embedding
            .as_ref()
            .filter(|(made_by, _)| made_by == model)
            .map(|(_, vector)| vector.as_slice())
    }
}

impl Ledger {
    /// Records an agent's `decision` on task `number` as
    /// [`crate::store::Store::record_agent_decision`] describes.
    pub(super) fn record_agent_decision(
        &mut self,
        number: u64,
        proof: &SecretHash,
        decision: AgentDecision,
        actor: &Account,
        at_ms: u64,
    ) -> Result<DecisionRecord, SyncError> {
        let session = self.proven_session(number, proof)?;
        let task = self.entry(number)?.task;
        let settles = decision.settles_forecast();
        let planned = decision_record::agent(decision, &task, self.project.agents_decide)?;
        self.touch(number, at_ms);
        let record = self.keep_decision(
            (Subject::task(number), EventKind::DecisionRecorded),
            planned,
            (actor, session),
            at_ms,
        );
        if settles {
            self.end_settling(number, record.seq);
            self.settle(number, Some(record.seq));
        }

        Ok(record)
    }

    /// Returns the recorded decisions `query` asks for, the latest first.
    pub(super) fn decision_records(&self, query: DecisionQuery) -> Vec<DecisionRecord> {
        self.records
            .iter()
            .rev()
            .map(|kept| &kept.record)
            .filter(|record| query.matches(record))
            .take(query.limit)
            .cloned()
            .collect()
    }

    /// Returns the live decisions of agents `query` asks for, as
    /// [`crate::store::Store::recent_agent_decisions`] describes.
    pub(super) fn recent_agent_decisions(&self, query: RecentQuery<'_>) -> RecentDecisions {
        let mut listed: Vec<DecidedTask> = self
            .records
            .iter()
            .rev()
            .map(|kept| &kept.record)
            .filter(|record| {
                record.basis == DecisionBasis::Agent
                    && record.ended_seq.is_none()
                    && record.at_ms >= query.since_ms
            })
            .filter_map(|record| {
                let task = self.entry(record.task?).ok()?.task;
                let asked_for = query
                    .creator
                    .is_none_or(|login| task.created_by.eq_ignore_ascii_case(login));

                asked_for.then(|| DecidedTask {
                    decision: record.clone(),
                    number: task.number,
                    title: task.title,
                })
            })
            .collect();
        let total = u64::try_from(listed.len()).unwrap_or(u64::MAX);
        listed.truncate(query.limit);

        RecentDecisions { listed, total }
    }

    /// Records the rule `draft` as the member `member`, as
    /// [`crate::store::Store::set_rule`] describes.
    pub(super) fn set_rule(
        &mut self,
        member: u64,
        draft: &RuleDraft,
        actor: &Account,
        at_ms: u64,
    ) -> Result<DecisionRecord, SyncError> {
        let role = self.role_of(member).ok_or(Refusal::ProjectNotFound)?;
        let planned = decision_record::rule(
            role,
            draft,
            Kept {
                live_rules: self
                    .records
                    .iter()
                    .filter(|kept| kept.is_live_rule())
                    .count(),
                replaced: draft.replaces.and_then(|seq| self.record_of(seq)),
                source: draft.source.and_then(|seq| self.record_of(seq)),
            },
        )?;
        let record = self.keep_decision(
            (Subject::project(), EventKind::RuleSet),
            planned,
            (actor, None),
            at_ms,
        );
        if let Some(replaced) = draft.replaces {
            self.end_decision(replaced, record.seq);
        }

        Ok(record)
    }

    /// Ends the live rule `seq` as the member `member`, as
    /// [`crate::store::Store::revoke_rule`] describes.
    pub(super) fn revoke_rule(
        &mut self,
        member: u64,
        seq: u64,
        actor: &Account,
        at_ms: u64,
    ) -> Result<DecisionRecord, SyncError> {
        let role = self.role_of(member).ok_or(Refusal::ProjectNotFound)?;
        let revoked = decision_record::revoke(role, self.record_of(seq))?.clone();
        let ended_seq = self.append(
            Subject::project(),
            EventKind::RuleRevoked,
            actor,
            None,
            Some(revoked.question.clone()),
            at_ms,
        );
        self.end_decision(seq, ended_seq);

        Ok(DecisionRecord {
            ended_seq: Some(ended_seq),
            ..revoked
        })
    }

    /// Returns the live decisions that have no vector `model` made, as the
    /// embedder reads them.
    pub(super) fn pending_decisions(&self, model: &str) -> Vec<PendingDecision> {
        self.records
            .iter()
            .filter(|kept| kept.record.ended_seq.is_none() && kept.vector_of(model).is_none())
            .map(|kept| PendingDecision {
                position: Position {
                    created_at_ms: kept.record.at_ms,
                    number: kept.record.seq,
                    project: self.project.id.key.as_str().to_owned(),
                },
                question: kept.record.question.clone(),
            })
            .collect()
    }

    /// Stores `vector`, made by `model`, as the vector of the decision `seq`,
    /// and returns whether the project has it live.
    pub(super) fn embed_decision(&mut self, seq: u64, model: &str, vector: &[f32]) -> bool {
        let Some(kept) = self
            .records
            .iter_mut()
            .find(|kept| kept.record.seq == seq && kept.record.ended_seq.is_none())
        else {
            return false;
        };
        kept.embedding = Some((model.to_owned(), vector.to_vec()));

        true
    }

    /// Returns the decisions `query` compares a question with, as
    /// [`crate::store::Store::earlier_decisions`] describes.
    pub(super) fn earlier_decisions(&self, query: EarlierQuery<'_>) -> Vec<Compared> {
        let mut others = 0;

        self.records
            .iter()
            .rev()
            .filter(|kept| query.matches(&kept.record))
            .filter(|kept| {
                if kept.record.basis == DecisionBasis::Rule {
                    return true;
                }
                others += 1;

                others <= query.limit
            })
            .map(|kept| Compared {
                decision: kept.record.clone(),
                vector: query
                    .model
                    .and_then(|model| kept.vector_of(model))
                    .map(<[f32]>::to_vec),
            })
            .collect()
    }

    /// Returns the recorded decision `seq`, if the project has it.
    pub(super) fn record_of(&self, seq: u64) -> Option<&DecisionRecord> {
        self.records
            .iter()
            .map(|kept| &kept.record)
            .find(|record| record.seq == seq)
    }

    /// Opens task `number`'s question again, and ends the decision that
    /// settled it, when the event `changed_seq` changed its forecast from `was`
    /// to `now` and that, with the input `recorded`, leaves it unsettled.
    pub(super) fn reopen_question(
        &mut self,
        (number, changed_seq): (u64, u64),
        recorded: Option<&HumanInputRecorded>,
        was: Option<&HumanInput>,
        now: &HumanInput,
    ) {
        if !stays_settled(recorded, was, now) {
            self.end_settling(number, changed_seq);
        }
    }

    /// Returns whether a recorded decision settles task `number`'s forecast.
    pub(super) fn is_settled(&self, number: u64) -> bool {
        self.settling(number).is_some()
    }

    /// Ends the decision that settled task `number`'s forecast, if one did,
    /// by the event `ended_seq` that answers it anew or opens it again.
    pub(super) fn end_settling(&mut self, number: u64, ended_seq: u64) {
        if let Some(settled) = self.settling(number) {
            self.end_decision(settled, ended_seq);
        }
        self.settle(number, None);
    }

    /// Returns the decision that settles task `number`'s forecast, if one does.
    fn settling(&self, number: u64) -> Option<u64> {
        self.tasks
            .iter()
            .find(|task| task.number == number)
            .and_then(|task| task.decided_seq)
    }

    /// Appends the event of `planned`, which `event` gives with its subject,
    /// as `by` at `at_ms`, and keeps and returns the decision it names.
    fn keep_decision(
        &mut self,
        (subject, kind): (Subject, EventKind),
        planned: Planned,
        (actor, session): (&Account, Option<String>),
        at_ms: u64,
    ) -> DecisionRecord {
        let seq = self.append(
            subject,
            kind,
            actor,
            session.clone(),
            Some(planned.body()),
            at_ms,
        );
        let record = planned.recorded(
            subject.task,
            decision_record::stamp(actor, session, seq, at_ms),
        );
        self.records.push(KeptDecision {
            embedding: None,
            record: record.clone(),
        });

        record
    }

    /// Marks the live decision `seq` ended by the event `ended_seq`.
    fn end_decision(&mut self, seq: u64, ended_seq: u64) {
        for kept in self
            .records
            .iter_mut()
            .filter(|kept| kept.record.seq == seq)
        {
            kept.record.ended_seq.get_or_insert(ended_seq);
        }
    }

    /// Stores the decision `seq`, or none, as what settles task `number`'s
    /// forecast.
    fn settle(&mut self, number: u64, seq: Option<u64>) {
        for stored in self.tasks.iter_mut().filter(|task| task.number == number) {
            stored.decided_seq = seq;
        }
    }
}
