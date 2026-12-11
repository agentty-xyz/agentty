//! A project's standing decisions. The rules live in
//! [`ag_sync_types::decision`], which every store
//! shares; these functions call them, map their refusals, and add what only
//! Sync decides: which role is the owner's.

use ag_sync_types::decision::{self, Set};
use ag_sync_types::human_input::Topic;
use ag_sync_types::model::{MemberRole, StandingDecision};

use crate::domain::account::Account;
use crate::domain::refusal::Refusal;

/// Returns the topic `name` names, as [`Topic::as_str`] spells it.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `topic` and the seven topics when
/// `name` is none of them.
pub fn topic(name: &str) -> Result<Topic, Refusal> {
    Topic::parse(name).ok_or_else(|| {
        let names: Vec<&str> = Topic::ALL.into_iter().map(Topic::as_str).collect();

        Refusal::invalid(format!("topic must be one of {}", names.join(", ")))
    })
}

/// Decides setting the decision of `topic` to `text` as `actor`, whose role
/// in the project is `role`, at `at_ms`, on a project whose decision of the
/// topic is `current`, by [`ag_sync_types::decision::plan_set`].
///
/// # Errors
///
/// Refuses with [`Refusal::NotOwner`] for any role but the owner's, with
/// [`Refusal::AlwaysAsks`] for a topic a person always answers, and with
/// [`Refusal::Invalid`] naming `text` for one outside its limits.
pub fn set(
    role: MemberRole,
    (topic, text): (Topic, &str),
    current: Option<&StandingDecision>,
    (actor, at_ms): (&Account, u64),
) -> Result<Set, Refusal> {
    decision::plan_set(
        role == MemberRole::Owner,
        topic,
        text,
        current,
        (&actor.github_login, at_ms),
    )
    .map_err(refusal)
}

/// Decides revoking the decision of `topic`, which the project keeps as
/// `current`, as a member whose role in the project is `role`, by
/// [`ag_sync_types::decision::plan_revoke`]. Returns the body of the
/// `decision_revoked`, or `None` when the project keeps none.
///
/// # Errors
///
/// Refuses with [`Refusal::NotOwner`] for any role but the owner's and with
/// [`Refusal::AlwaysAsks`] for a topic a person always answers.
pub fn revoke(
    role: MemberRole,
    topic: Topic,
    current: Option<&StandingDecision>,
) -> Result<Option<String>, Refusal> {
    decision::plan_revoke(role == MemberRole::Owner, topic, current).map_err(refusal)
}

/// Returns the refusal of the rules as Sync words it.
fn refusal(refused: decision::Refusal) -> Refusal {
    match refused {
        decision::Refusal::AlwaysAsks(message) => Refusal::AlwaysAsks(message),
        decision::Refusal::Invalid(message) => Refusal::Invalid(message),
        decision::Refusal::NotOwner => Refusal::NotOwner,
    }
}

#[cfg(test)]
#[path = "decision_test.rs"]
mod tests;
