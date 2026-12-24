//! The rules of a person's answer to a task's question, and of the change it
//! makes when an agent had decided the question. Sync's stores and its readers
//! both decide by them.
//!
//! Each answer is a decision of the person's own, which ends the one it
//! replaces. That a person changed what an agent decided is stored nowhere
//! else: [`changes`] derives it from the decisions of the task, so every
//! reader sees the same changes.

use crate::decision_record::{DecisionBasis, DecisionRecord, Planned};
use crate::human_input;
use crate::model::HumanInput;

/// An answer a person gives, as the session or the page that records it
/// states it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PersonAnswer {
    /// The `seq` of the decision the answer changes, or `None` for an answer
    /// to the task's forecast.
    pub decision: Option<u64>,
    /// The label of the session that records it, if it gives one.
    pub session: Option<String>,
    /// The person's words, 1 to
    /// [`HUMAN_INPUT_TEXT_MAX_CHARS`](crate::limit::HUMAN_INPUT_TEXT_MAX_CHARS)
    /// characters.
    pub text: String,
}

/// What a person's answer is checked against: the question of its task as the
/// project keeps it, and who answers.
#[derive(Clone, Copy, Debug)]
pub struct Answered<'task> {
    /// The `seq` of the decision that settles the forecast, if one does.
    pub decided_seq: Option<u64>,
    /// The task's forecast.
    pub forecast: Option<&'task HumanInput>,
    /// Whether the account that answers may change what an agent decided: the
    /// project's owner and the task's creator may.
    pub may_change: bool,
    /// Every decision about the task, the ended ones too, in any order.
    pub records: &'task [DecisionRecord],
}

/// An allowed answer that its event has still to name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlannedAnswer {
    /// Whether it answers the task's forecast, so that it becomes the task's
    /// recorded input.
    pub answers_forecast: bool,
    /// The decision it changes, when an agent made that one or a person's
    /// change of it.
    pub changed: Option<DecisionRecord>,
    /// The answer as a decision.
    pub decision: Planned,
}

/// A decision of an agent that a person changed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionChange {
    /// The person's latest answer, which the work follows.
    pub answer: DecisionRecord,
    /// The agent's decision, which the first change replaced.
    pub decided: DecisionRecord,
    /// The person's answers between the two, the oldest first.
    pub earlier: Vec<DecisionRecord>,
}

/// Why a person's answer is refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Refusal {
    /// A value is outside its limits or names no decision the answer can
    /// change; the text names the field first.
    Invalid(String),
    /// The account may not change what an agent decided on the task.
    NotChanger,
}

/// Decides a person's `answer` to a task that stands as `asked` says. For an
/// answer that names no decision, the caller has checked that the task is open
/// and that its forecast takes one.
///
/// # Errors
///
/// Refuses as [`Refusal::Invalid`] a `decision` that names no standing
/// decision of an agent, or change of one, on the task, a `text` outside its
/// limits, and one that repeats the decision it changes. Refuses as
/// [`Refusal::NotChanger`] a change by an account that may make none.
pub fn plan_answer(answer: &PersonAnswer, asked: Answered<'_>) -> Result<PlannedAnswer, Refusal> {
    let changed = match answer.decision {
        Some(seq) => Some(standing(asked.records, seq)?),
        None => asked
            .decided_seq
            .and_then(|seq| record(asked.records, seq))
            .filter(|settling| is_of_agent(asked.records, settling)),
    };
    if changed.is_some() && !asked.may_change {
        return Err(Refusal::NotChanger);
    }
    let text = human_input::answer(&answer.text).map_err(Refusal::Invalid)?;
    if changed.is_some_and(|changed| changed.choice == text) {
        return Err(Refusal::Invalid(
            "text is what the decision says already, so there is nothing to change".to_owned(),
        ));
    }
    let answers_forecast = answer.decision.is_none() || answer.decision == asked.decided_seq;
    let (question, topic) = changed.map_or_else(
        || {
            let asks = asked.forecast;

            (
                asks.and_then(|forecast| forecast.what.clone())
                    .unwrap_or_default(),
                asks.and_then(|forecast| forecast.topic),
            )
        },
        |changed| (changed.question.clone(), changed.topic),
    );

    Ok(PlannedAnswer {
        answers_forecast,
        changed: changed.cloned(),
        decision: Planned::of_person((question, topic), text, answers_forecast),
    })
}

/// Returns the decisions of agents among `records`, the decisions of one task
/// in any order, that a person changed, by the `seq` of the agent's: each with
/// the person's latest answer. The change of a forecast that ends an answer
/// afterwards leaves it a change.
pub fn changes(records: &[DecisionRecord]) -> Vec<DecisionChange> {
    let mut of_agents: Vec<&DecisionRecord> = records
        .iter()
        .filter(|decision| decision.basis == DecisionBasis::Agent)
        .collect();
    of_agents.sort_by_key(|decision| decision.seq);

    of_agents
        .into_iter()
        .filter_map(|decision| {
            let mut earlier = Vec::new();
            let mut answer = successor(records, decision)?;
            if answer.basis != DecisionBasis::Person {
                return None;
            }
            while let Some(later) = successor(records, answer) {
                earlier.push(answer.clone());
                answer = later;
            }

            Some(DecisionChange {
                answer: answer.clone(),
                decided: decision.clone(),
                earlier,
            })
        })
        .collect()
}

/// Returns the decision `seq` of `records` when an agent made it, or a person
/// changed what an agent decided with it, and nothing has replaced it.
fn standing(records: &[DecisionRecord], seq: u64) -> Result<&DecisionRecord, Refusal> {
    let Some(named) = record(records, seq).filter(|named| is_of_agent(records, named)) else {
        return Err(Refusal::Invalid(
            "decision must be the seq of a decision that an agent made on the task, as get_task \
             shows it; leave it out to answer the task's forecast"
                .to_owned(),
        ));
    };
    if named.ended_seq.is_none() {
        return Ok(named);
    }
    let mut latest = named;
    while let Some(later) = successor(records, latest) {
        latest = later;
    }
    let stands = if latest.ended_seq.is_none() {
        format!(
            "{} replaced it: read the task again with get_task",
            latest.seq
        )
    } else {
        "since its question was answered or changed: answer the task's forecast without decision, \
         or, when the task is closed, file a follow-up"
            .to_owned()
    };

    Err(Refusal::Invalid(format!(
        "decision {seq} no longer stands, {stands}"
    )))
}

/// Returns whether `decision` is an agent's, or follows from one through the
/// decisions that `records` say it replaced.
fn is_of_agent(records: &[DecisionRecord], decision: &DecisionRecord) -> bool {
    let mut earlier = Some(decision);
    while let Some(found) = earlier {
        if found.basis == DecisionBasis::Agent {
            return true;
        }
        earlier = records
            .iter()
            .find(|record| record.ended_seq == Some(found.seq));
    }

    false
}

/// Returns the decision of `records` that replaced `decision`, if one did.
fn successor<'records>(
    records: &'records [DecisionRecord],
    decision: &DecisionRecord,
) -> Option<&'records DecisionRecord> {
    record(records, decision.ended_seq?)
}

/// Returns the decision of `records` that the event `seq` recorded.
fn record(records: &[DecisionRecord], seq: u64) -> Option<&DecisionRecord> {
    records.iter().find(|decision| decision.seq == seq)
}

#[cfg(test)]
#[path = "decision_change_test.rs"]
mod tests;
