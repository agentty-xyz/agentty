//! A project's recorded decisions. The rules live in
//! [`ag_sync_types::decision_record`], which every store shares; these
//! functions call them, map their refusals, and add what only Sync decides:
//! which role is the owner's, and which task is asked.

use ag_sync_types::decision_record::{
    self, AgentDecision, Asked, DecisionBasis, DecisionRecord, Planned, RuleDraft, Stamp,
};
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

impl DecisionQuery {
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
    decision_record::plan_agent(
        decision,
        Asked {
            agents_decide,
            forecast: task.human_input.as_ref(),
            recorded: task.human_input_recorded.as_ref(),
        },
    )
    .map_err(refusal)
}

/// Decides approving the rule `draft` as a member whose role in the project
/// is `role`, by [`ag_sync_types::decision_record::plan_rule`]; `source` and
/// `replaced` are the decisions it names, if the project has them.
///
/// # Errors
///
/// Refuses with [`Refusal::NotOwner`] for any role but the owner's and with
/// [`Refusal::Invalid`] a value outside its limits or a decision it cannot
/// name.
pub fn rule(
    role: MemberRole,
    draft: &RuleDraft,
    source: Option<&DecisionRecord>,
    replaced: Option<&DecisionRecord>,
) -> Result<Planned, Refusal> {
    decision_record::plan_rule(role == MemberRole::Owner, draft, source, replaced).map_err(refusal)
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
        decision_record::Refusal::NotDecidable(message) => Refusal::NotDecidable(message),
        decision_record::Refusal::NotOwner => Refusal::NotOwner,
    }
}

#[cfg(test)]
#[path = "decision_record_test.rs"]
mod tests;
