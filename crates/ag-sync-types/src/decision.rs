//! The rules of a project's standing decisions, which Sync's stores and its
//! readers both decide by.
//!
//! A standing decision is the owner's answer to every question of one
//! topic in one project. Only the owner sets, edits, or revokes one, and a
//! topic a person always answers takes none. A decision answers the open
//! tasks whose forecast names its topic and that no one has answered.

use crate::human_input::{self, Level, Topic};
use crate::limit::NOTE_MAX_CHARS;
use crate::model::{HumanInput, HumanInputRecorded, StandingDecision};

/// Why a change of a standing decision is refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Refusal {
    /// The topic is one a person always answers; the text names the topics
    /// and says so.
    AlwaysAsks(String),
    /// The text is outside its limits; the text of the refusal names
    /// `text`.
    Invalid(String),
    /// The member that asks is not the project's owner.
    NotOwner,
}

/// What an allowed setting of a standing decision stores, and the body of
/// its `decision_set`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Set {
    /// The event's body: the topic and the text, with the text it
    /// replaced. `None` when the project keeps that text already, which
    /// changes nothing and appends nothing.
    pub body: Option<String>,
    /// The decision the project keeps after the change.
    pub decision: StandingDecision,
}

/// Decides setting the decision of `topic` to `text` as the member that
/// `owner` says is the project's owner, whose login is `set_by`, at `at_ms`,
/// on a project whose decision of the topic is `current`. A project that
/// keeps that text already keeps its decision as it is, with who set it and
/// when, and the setting has no body.
///
/// # Errors
///
/// Refuses as [`Refusal::NotOwner`] for any member but the owner, then as
/// [`Refusal::AlwaysAsks`] for a topic a person always answers, and then as
/// [`Refusal::Invalid`] for a text that is empty once cleaned or longer
/// than
/// [`STANDING_DECISION_TEXT_MAX_CHARS`](crate::limit::STANDING_DECISION_TEXT_MAX_CHARS).
pub fn plan_set(
    owner: bool,
    topic: Topic,
    text: &str,
    current: Option<&StandingDecision>,
    (set_by, at_ms): (&str, u64),
) -> Result<Set, Refusal> {
    check(owner, topic)?;
    let text = human_input::answer(text).map_err(Refusal::Invalid)?;
    if let Some(current) = current.filter(|current| current.text == text) {
        return Ok(Set {
            body: None,
            decision: current.clone(),
        });
    }
    let body = set_body(topic, &text, current.map(|current| current.text.as_str()));

    Ok(Set {
        body: Some(body),
        decision: StandingDecision {
            set_at_ms: at_ms,
            set_by: set_by.to_owned(),
            text,
            topic,
        },
    })
}

/// Decides revoking the decision of `topic` as the member that `owner` says
/// is the project's owner, on a project whose decision of the topic is
/// `current`. Returns the body of the `decision_revoked`, the topic, or
/// `None` when the project keeps none, which changes nothing.
///
/// # Errors
///
/// Refuses as [`Refusal::NotOwner`] for any member but the owner, and then
/// as [`Refusal::AlwaysAsks`] for a topic a person always answers.
pub fn plan_revoke(
    owner: bool,
    topic: Topic,
    current: Option<&StandingDecision>,
) -> Result<Option<String>, Refusal> {
    check(owner, topic)?;

    Ok(current.map(|_| topic.as_str().to_owned()))
}

/// What answering a task from a standing decision stores, and the body of
/// its `human_input_recorded`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Recording {
    /// The event's body: `from the standing decision on merge: <text>`, cut
    /// to [`NOTE_MAX_CHARS`] characters.
    pub body: String,
    /// The recorded input the task keeps: the decision's text, setter, and
    /// time, and its topic.
    pub recorded: HumanInputRecorded,
}

/// Returns what answering a task from `decision` stores: the decision's
/// text as the recorded input, given by its setter at the time it was set,
/// naming its topic.
pub fn recording(decision: &StandingDecision) -> Recording {
    let prefix = format!(
        "from the standing decision on {}: ",
        decision.topic.as_str()
    );
    let room = NOTE_MAX_CHARS.saturating_sub(prefix.chars().count());

    Recording {
        body: format!("{prefix}{}", cut(&decision.text, room)),
        recorded: HumanInputRecorded {
            at_ms: decision.set_at_ms,
            by: decision.set_by.clone(),
            text: decision.text.clone(),
            topic: Some(decision.topic),
        },
    }
}

/// Returns the body of the `human_input_withdrawn` that withdrawing the
/// answer of the decision of `topic` appends to a task.
pub fn withdrawal_body(topic: Topic) -> String {
    format!("from the standing decision on {}", topic.as_str())
}

/// Returns whether `decision` answers an open task with the forecast
/// `forecast` and the recorded input `recorded`: the forecast is above
/// `none`, names the decision's topic, and no one has answered it. A
/// person's answer, or another decision's, is never replaced.
pub fn matches(
    decision: &StandingDecision,
    forecast: Option<&HumanInput>,
    recorded: Option<&HumanInputRecorded>,
) -> bool {
    recorded.is_none()
        && forecast.is_some_and(|forecast| {
            forecast.level != Level::None && forecast.topic == Some(decision.topic)
        })
}

/// Returns whether the recorded input `recorded` is the answer of the
/// decision of `topic`, which editing the decision re-records and revoking
/// it withdraws.
pub fn owns(topic: Topic, recorded: Option<&HumanInputRecorded>) -> bool {
    recorded.is_some_and(|recorded| recorded.topic == Some(topic))
}

/// Returns the topic of the standing decision whose answer `recorded` is to
/// be withdrawn from a task whose forecast changed to `now`: one that does
/// not cover the changed question, by [`human_input::answers_forecast`].
/// Returns `None` for a person's answer, which stays whatever is asked.
pub fn outdated(recorded: Option<&HumanInputRecorded>, now: &HumanInput) -> Option<Topic> {
    recorded
        .filter(|recorded| !human_input::answers_forecast(recorded, now))
        .and_then(|recorded| recorded.topic)
}

/// Returns whether setting `decision`, which changed the project's decision
/// of its topic, records its answer on an open task with the forecast
/// `forecast` and the recorded input `recorded`: it [`matches`] the task, or
/// it already [`owns`] the task's answer, which the new text replaces.
pub fn answers(
    decision: &StandingDecision,
    forecast: Option<&HumanInput>,
    recorded: Option<&HumanInputRecorded>,
) -> bool {
    matches(decision, forecast, recorded) || owns(decision.topic, recorded)
}

/// Orders `decisions` by topic, as [`Topic::ALL`] lists the topics, which is
/// how every read answers them.
pub fn sort(decisions: &mut [StandingDecision]) {
    decisions.sort_by_key(|decision| Topic::ALL.iter().position(|topic| *topic == decision.topic));
}

/// Returns the text of the refusal of a decision for `topic`, which a
/// person always answers: it names every such topic.
pub fn always_asks_message(topic: Topic) -> String {
    let always: Vec<&str> = Topic::ALL
        .into_iter()
        .filter(|topic| topic.always_asks())
        .map(Topic::as_str)
        .collect();

    format!(
        "No standing decision answers {}: a person is always asked about {}.",
        topic.as_str(),
        always.join(", ")
    )
}

/// Checks that the member that `owner` says is the project's owner may
/// change the decision of `topic`.
fn check(owner: bool, topic: Topic) -> Result<(), Refusal> {
    if !owner {
        return Err(Refusal::NotOwner);
    }
    if topic.always_asks() {
        return Err(Refusal::AlwaysAsks(always_asks_message(topic)));
    }

    Ok(())
}

/// Returns the body of a `decision_set` of `text` for `topic`, which
/// replaced the text `was` when there was one, cut to [`NOTE_MAX_CHARS`]
/// characters: the text first, and then the old text when room is left for
/// it.
fn set_body(topic: Topic, text: &str, was: Option<&str>) -> String {
    let prefix = format!("{}: ", topic.as_str());
    let head = format!(
        "{prefix}{}",
        cut(text, NOTE_MAX_CHARS - prefix.chars().count())
    );
    let Some(was) = was else {
        return head;
    };
    // `, was "` comes before the old text and `"` after it.
    let room = NOTE_MAX_CHARS.saturating_sub(head.chars().count() + 8);
    if room == 0 {
        return head;
    }

    format!("{head}, was \"{}\"", cut(was, room))
}

/// Returns `text`, or its first characters and an ellipsis when it is
/// longer than `room` characters.
fn cut(text: &str, room: usize) -> String {
    if text.chars().count() <= room {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(room - 1).collect();
    cut.push('…');

    cut
}

#[cfg(test)]
#[path = "decision_test.rs"]
mod tests;
