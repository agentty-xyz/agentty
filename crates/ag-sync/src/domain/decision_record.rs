//! A project's recorded decisions. The rules live in
//! [`ag_sync_types::decision_record`], which every store shares; these
//! functions call them, map their refusals, and add what only Sync decides:
//! which role is the owner's, and which task is asked.

use ag_sync_types::decision_record::{
    self, AgentDecision, DecisionBasis, DecisionRecord, Kept, Planned, RuleDraft, Stamp,
};
use ag_sync_types::human_input::Topic;
use ag_sync_types::model::MemberRole;

use crate::domain::account::Account;
use crate::domain::refusal::Refusal;
use crate::domain::task::Task;

/// Which of a project's recorded decisions a read answers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecisionQuery {
    /// Only those on this basis, or on every basis.
    pub basis: Option<DecisionBasis>,
    /// The most it answers.
    pub limit: usize,
    /// Whether it leaves out those that were replaced or revoked.
    pub live: bool,
    /// Only those about this task, or about every task and none.
    pub task: Option<u64>,
}

/// Which of a project's live decisions of agents a read answers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RecentQuery<'login> {
    /// Only those about tasks that the account of this login created, or
    /// about every task.
    pub creator: Option<&'login str>,
    /// The most it lists.
    pub limit: usize,
    /// Only those made then or later, in Unix epoch milliseconds.
    pub since_ms: u64,
}

/// Which of a project's live decisions of agents a digest reads.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DigestQuery {
    /// Only those recorded after the event of this `seq`.
    pub after_seq: u64,
    /// The most it lists, at least 1.
    pub limit: usize,
    /// Only those recorded by the event of this `seq` or before it.
    pub through_seq: u64,
}

/// What a [`DigestQuery`] answers.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DigestDecisions {
    /// The `seq` of the latest of them all, listed or not; none without any.
    pub last_seq: Option<u64>,
    /// The decisions, the oldest first, at most the query's limit.
    pub listed: Vec<DecidedTask>,
    /// How many there are in all.
    pub total: u64,
}

/// An agent's decision with the title of its task.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecidedTask {
    /// The decision, whose basis is the agent's.
    pub decision: DecisionRecord,
    /// The number of its task.
    pub number: u64,
    /// The title of its task, as stored.
    pub title: String,
}

/// What a [`RecentQuery`] answers.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RecentDecisions {
    /// The decisions, the latest first, at most the query's limit.
    pub listed: Vec<DecidedTask>,
    /// How many there are in all.
    pub total: u64,
}

impl DecisionQuery {
    /// Returns the query for every decision about task `number`, the ended
    /// ones too.
    pub fn about(number: u64) -> Self {
        Self {
            basis: None,
            limit: usize::MAX,
            live: false,
            task: Some(number),
        }
    }

    /// Returns whether the query answers `record`, its limit aside.
    pub fn matches(&self, record: &DecisionRecord) -> bool {
        self.basis.is_none_or(|basis| basis == record.basis)
            && self.task.is_none_or(|task| Some(task) == record.task)
            && !(self.live && record.ended_seq.is_some())
    }
}

/// Decides an agent's `decision` on `task`, which it holds, in a project where
/// agents decide when `agents_decide` says so, by
/// [`ag_sync_types::decision_record::plan_agent`].
///
/// # Errors
///
/// Refuses with [`Refusal::NotDecidable`] a question that is not the agent's
/// to decide and with [`Refusal::Invalid`] a value outside its limits.
pub fn agent(
    decision: AgentDecision,
    task: &Task,
    agents_decide: bool,
) -> Result<Planned, Refusal> {
    decision_record::plan_agent(decision, task.asked(agents_decide)).map_err(refusal)
}

/// Checks that an agent may decide a question about `topic`, by
/// [`ag_sync_types::decision_record::check_topic`].
///
/// # Errors
///
/// Refuses with [`Refusal::NotDecidable`] a topic a person always answers.
pub fn check_topic(topic: Option<Topic>) -> Result<(), Refusal> {
    decision_record::check_topic(topic).map_err(refusal)
}

/// Decides approving the rule `draft` as a member whose role in the project
/// is `role`, by [`ag_sync_types::decision_record::plan_rule`], in a project
/// that keeps `kept`.
///
/// # Errors
///
/// Refuses with [`Refusal::NotOwner`] for any role but the owner's, with
/// [`Refusal::Invalid`] a value outside its limits or a decision it cannot
/// name, and with [`Refusal::LimitReached`] one live rule too many.
pub fn rule(role: MemberRole, draft: &RuleDraft, kept: Kept<'_>) -> Result<Planned, Refusal> {
    decision_record::plan_rule(role == MemberRole::Owner, draft, kept).map_err(refusal)
}

/// Decides revoking `kept` as a member whose role in the project is `role`,
/// by [`ag_sync_types::decision_record::plan_revoke`]. Returns the rule, whose
/// question is the body of the `rule_revoked`.
///
/// # Errors
///
/// Refuses with [`Refusal::NotOwner`] for any role but the owner's and with
/// [`Refusal::Invalid`] unless `kept` is a live rule.
pub fn revoke(role: MemberRole, kept: Option<&DecisionRecord>) -> Result<&DecisionRecord, Refusal> {
    decision_record::plan_revoke(role == MemberRole::Owner, kept).map_err(refusal)
}

/// Decides setting whether agents decide to `on`, which is `current` now, as
/// a member whose role in the project is `role`, by
/// [`ag_sync_types::decision_record::plan_agents_decide`]. Returns the body of
/// the `agents_decide_set`, or `None` when nothing changes.
///
/// # Errors
///
/// Refuses with [`Refusal::NotOwner`] for any role but the owner's.
pub fn agents_decide(
    role: MemberRole,
    current: bool,
    on: bool,
) -> Result<Option<&'static str>, Refusal> {
    decision_record::plan_agents_decide(role == MemberRole::Owner, current, on).map_err(refusal)
}

/// Returns the stamp of the decision that the event `seq` records as `actor`
/// with the `session` label at `at_ms`.
pub fn stamp(actor: &Account, session: Option<String>, seq: u64, at_ms: u64) -> Stamp {
    Stamp {
        at_ms,
        by_github_id: actor.github_id,
        by_login: actor.github_login.clone(),
        seq,
        session,
    }
}

/// Returns the refusal of the rules as Sync words it.
fn refusal(refused: decision_record::Refusal) -> Refusal {
    match refused {
        decision_record::Refusal::Invalid(message) => Refusal::Invalid(message),
        decision_record::Refusal::LimitReached(message) => Refusal::LimitReached(message),
        decision_record::Refusal::NotDecidable(message) => Refusal::NotDecidable(message),
        decision_record::Refusal::NotOwner => Refusal::NotOwner,
    }
}

#[cfg(test)]
#[path = "decision_record_test.rs"]
mod tests;
