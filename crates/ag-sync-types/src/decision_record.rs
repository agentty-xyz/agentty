//! The rules of a project's recorded decisions, which Sync's stores and its
//! readers both decide by.
//!
//! A decision is the answer to one question: a person's, an agent's, or, as
//! a rule, guidance the owner approved. Once recorded its text never changes;
//! one that is replaced or revoked names the event that ended it. An agent's
//! decision may settle its task's forecast, and never one that needs a person.
//! A standing decision, which answers every question of one topic, is another
//! thing: [`crate::decision`] holds its rules.

use serde::{Deserialize, Serialize};

use crate::human_input::{self, Level, Topic};
use crate::limit::{
    AGENT_CHOICE_MAX_CHARS, DECISION_OPTIONS_MAX, DECISION_OPTIONS_MIN,
    DECISION_QUESTION_MAX_CHARS, DECISION_REASON_MAX_CHARS, DECISION_UNDO_MAX_CHARS,
    RULE_TEXT_MAX_CHARS, RULES_MAX,
};
use crate::model::{HumanInput, HumanInputRecorded};
use crate::text;

/// On what a recorded decision stands: whose choice it is.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionBasis {
    /// The agent that held the task chose.
    Agent,
    /// A person answered.
    Person,
    /// The owner approved it as guidance for later work.
    Rule,
}

impl DecisionBasis {
    /// Returns the basis's name, as it is serialized and stored.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Person => "person",
            Self::Rule => "rule",
        }
    }

    /// Returns the basis `name` names, as [`DecisionBasis::as_str`] spells it.
    pub fn parse(name: &str) -> Option<Self> {
        [Self::Agent, Self::Person, Self::Rule]
            .into_iter()
            .find(|basis| basis.as_str() == name)
    }
}

/// A decision a project keeps, named by its `seq`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DecisionRecord {
    /// When it was made, in Unix epoch milliseconds.
    pub at_ms: u64,
    /// Whose choice it is.
    pub basis: DecisionBasis,
    /// The GitHub identifier of the account that made it, or `None` when it
    /// is unknown.
    pub by_github_id: Option<u64>,
    /// The login of the account that made it.
    pub by_login: String,
    /// The choice, the answer, or the rule's text, as Markdown.
    pub choice: String,
    /// The `seq` of the event that replaced or revoked it, or `None` while it
    /// is live.
    pub ended_seq: Option<u64>,
    /// What an agent chose from, its choice included; empty for any other
    /// basis.
    pub options: Vec<String>,
    /// The question, on one line.
    pub question: String,
    /// Why; an agent always says.
    pub reason: Option<String>,
    /// The `seq` of the event that recorded it, which names it.
    pub seq: u64,
    /// The label of the session that recorded it, if it gave one.
    pub session: Option<String>,
    /// The `seq` of the decision a rule was made from, if any.
    pub source_seq: Option<u64>,
    /// The number of the task whose question it answers; `None` only for a
    /// rule.
    pub task: Option<u64>,
    /// What the question is about, if it names a topic.
    pub topic: Option<Topic>,
    /// How to undo the choice; an agent always says.
    pub undo: Option<String>,
}

impl DecisionRecord {
    /// Returns the topic of the decision when a standing decision can answer
    /// it. The owner who makes a rule of such a decision may want that instead:
    /// a rule only guides an agent, and a standing decision answers every
    /// question of its topic.
    pub fn standing_topic(&self) -> Option<Topic> {
        self.topic.filter(|topic| !topic.always_asks())
    }
}

/// Why a change of a project's recorded decisions is refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Refusal {
    /// A value is outside its limits; the text names the field first.
    Invalid(String),
    /// The project has [`RULES_MAX`] live rules already; the text says how to
    /// make room.
    LimitReached(String),
    /// The question is not the agent's to decide; the text says why.
    NotDecidable(String),
    /// The member that asks is not the project's owner.
    NotOwner,
}

/// What an agent's decision answers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DecisionSubject {
    /// The forecast of the task, which the decision settles: the question and
    /// the topic are the forecast's.
    Forecast,
    /// A question of the agent's own, which settles nothing.
    Question {
        /// The question, one line of 1 to [`DECISION_QUESTION_MAX_CHARS`]
        /// characters.
        question: String,
        /// What it is about, if it names a topic.
        topic: Option<Topic>,
    },
}

/// A decision as the agent that holds a task states it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentDecision {
    /// The option it chose, 1 to [`AGENT_CHOICE_MAX_CHARS`] characters.
    pub choice: String,
    /// What it chose from, [`DECISION_OPTIONS_MIN`] to
    /// [`DECISION_OPTIONS_MAX`] different texts, the choice among them.
    pub options: Vec<String>,
    /// Why, 1 to [`DECISION_REASON_MAX_CHARS`] characters.
    pub reason: String,
    /// What it answers.
    pub subject: DecisionSubject,
    /// How to undo the choice, 1 to [`DECISION_UNDO_MAX_CHARS`] characters.
    pub undo: String,
}

impl AgentDecision {
    /// Returns whether the decision settles its task's forecast.
    pub fn settles_forecast(&self) -> bool {
        self.subject == DecisionSubject::Forecast
    }
}

/// What an agent's decision is checked against: its task's question as the
/// project keeps it.
#[derive(Clone, Copy, Debug)]
pub struct Asked<'task> {
    /// Whether agents decide in the project.
    pub agents_decide: bool,
    /// The task's forecast.
    pub forecast: Option<&'task HumanInput>,
    /// The task's recorded input.
    pub recorded: Option<&'task HumanInputRecorded>,
}

/// A rule as the owner approves it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuleDraft {
    /// The question it guides, one line of 1 to
    /// [`DECISION_QUESTION_MAX_CHARS`] characters.
    pub question: String,
    /// The `seq` of the live rule it replaces, if any.
    pub replaces: Option<u64>,
    /// The `seq` of the decision it is made from, if any.
    pub source: Option<u64>,
    /// The guidance, 1 to [`RULE_TEXT_MAX_CHARS`] characters.
    pub text: String,
}

/// What a rule's draft is checked against: what the project keeps under its
/// lock.
#[derive(Clone, Copy, Debug, Default)]
pub struct Kept<'project> {
    /// How many live rules the project has.
    pub live_rules: usize,
    /// The decision that the draft's `replaces` names, if the project has it.
    pub replaced: Option<&'project DecisionRecord>,
    /// The decision that the draft's `source` names, if the project has it.
    pub source: Option<&'project DecisionRecord>,
}

/// Who recorded a decision, when, and with which event.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Stamp {
    /// When, in Unix epoch milliseconds.
    pub at_ms: u64,
    /// The account's GitHub identifier.
    pub by_github_id: u64,
    /// The account's login.
    pub by_login: String,
    /// The `seq` of the recording event.
    pub seq: u64,
    /// The label of the session, if it gave one.
    pub session: Option<String>,
}

/// An allowed decision that its event has still to name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Planned {
    answers_forecast: bool,
    basis: DecisionBasis,
    choice: String,
    options: Vec<String>,
    question: String,
    reason: Option<String>,
    source_seq: Option<u64>,
    topic: Option<Topic>,
    undo: Option<String>,
}

impl Planned {
    /// Returns the answer `text` of a person to `question`, whose topic is
    /// `topic`, which answers its task's forecast when `answers_forecast`
    /// says so. The caller has checked each against its limits.
    pub(crate) fn of_person(
        (question, topic): (String, Option<Topic>),
        text: String,
        answers_forecast: bool,
    ) -> Self {
        Self {
            answers_forecast,
            basis: DecisionBasis::Person,
            choice: text,
            options: Vec::new(),
            question,
            reason: None,
            source_seq: None,
            topic,
            undo: None,
        }
    }

    /// Returns the body of the event that records it: the question on the
    /// first line, and the choice from the second on. A person's answer to
    /// its task's forecast, which holds the question, is the answer alone.
    pub fn body(&self) -> String {
        if self.answers_forecast {
            return self.choice.clone();
        }

        format!("{}\n{}", self.question, self.choice)
    }

    /// Returns the decision as the project keeps it, about `task`, recorded
    /// as `stamp` says.
    pub fn recorded(self, task: Option<u64>, stamp: Stamp) -> DecisionRecord {
        DecisionRecord {
            at_ms: stamp.at_ms,
            basis: self.basis,
            by_github_id: Some(stamp.by_github_id),
            by_login: stamp.by_login,
            choice: self.choice,
            ended_seq: None,
            options: self.options,
            question: self.question,
            reason: self.reason,
            seq: stamp.seq,
            session: stamp.session,
            source_seq: self.source_seq,
            task,
            topic: self.topic,
            undo: self.undo,
        }
    }
}

/// Decides an agent's `decision` on a task whose question is `asked`. The
/// caller has checked that the agent holds the task.
///
/// # Errors
///
/// Refuses as [`Refusal::NotDecidable`] a decision that settles a forecast
/// when agents do not decide in the project, the task asks nothing, only a
/// person answers it, or it has a recorded answer, one whose own question
/// names a topic a person always answers, and one that names no way to undo
/// it. Refuses as [`Refusal::Invalid`] a value outside its limits.
pub fn plan_agent(decision: AgentDecision, asked: Asked<'_>) -> Result<Planned, Refusal> {
    let (question, topic) = match decision.subject {
        DecisionSubject::Forecast => settled_question(asked)?,
        DecisionSubject::Question { question, topic } => {
            check_topic(topic)?;

            (question, topic)
        }
    };
    if text::text(&decision.undo).is_empty() {
        return Err(Refusal::NotDecidable(
            "A choice that names no way to undo it is a person's, so raise the task's forecast to \
             required with edit_task, with the question in what"
                .to_owned(),
        ));
    }
    let question = checked_question(&question)?;
    let count = decision.options.len();
    if !(DECISION_OPTIONS_MIN..=DECISION_OPTIONS_MAX).contains(&count) {
        return Err(Refusal::Invalid(format!(
            "options must be {DECISION_OPTIONS_MIN} to {DECISION_OPTIONS_MAX} texts"
        )));
    }
    let mut options: Vec<String> = Vec::with_capacity(count);
    for option in &decision.options {
        let option = checked("options", option, AGENT_CHOICE_MAX_CHARS)?;
        if options.contains(&option) {
            return Err(Refusal::Invalid(
                "options must differ from one another".to_owned(),
            ));
        }
        options.push(option);
    }
    let choice = checked("choice", &decision.choice, AGENT_CHOICE_MAX_CHARS)?;
    if !options.contains(&choice) {
        return Err(Refusal::Invalid(
            "choice must be one of the options".to_owned(),
        ));
    }

    Ok(Planned {
        answers_forecast: false,
        basis: DecisionBasis::Agent,
        choice,
        options,
        question,
        reason: Some(checked(
            "reason",
            &decision.reason,
            DECISION_REASON_MAX_CHARS,
        )?),
        source_seq: None,
        topic,
        undo: Some(checked("undo", &decision.undo, DECISION_UNDO_MAX_CHARS)?),
    })
}

/// Checks that an agent may decide a question about `topic`.
///
/// # Errors
///
/// Refuses as [`Refusal::NotDecidable`] a topic a person always answers.
pub fn check_topic(topic: Option<Topic>) -> Result<(), Refusal> {
    match topic.filter(|topic| topic.always_asks()) {
        Some(topic) => Err(Refusal::NotDecidable(format!(
            "A person is always asked about {}, so no agent decides it",
            topic.as_str()
        ))),
        None => Ok(()),
    }
}

/// Decides approving the rule `draft` as the member that `owner` says is the
/// project's owner, in a project that keeps `kept`. The rule takes the topic of
/// its source. One that replaces another needs no free place.
///
/// # Errors
///
/// Refuses as [`Refusal::NotOwner`] for any member but the owner, and then as
/// [`Refusal::Invalid`] a value outside its limits, a `source` the project
/// lacks or whose topic a person always answers, and a `replaces` that names no
/// live rule. Refuses as [`Refusal::LimitReached`] one more live rule than
/// [`RULES_MAX`].
pub fn plan_rule(owner: bool, draft: &RuleDraft, kept: Kept<'_>) -> Result<Planned, Refusal> {
    if !owner {
        return Err(Refusal::NotOwner);
    }
    let question = checked_question(&draft.question)?;
    let choice = checked("text", &draft.text, RULE_TEXT_MAX_CHARS)?;
    if draft.source.is_some() && kept.source.is_none() {
        return Err(Refusal::Invalid(
            "source must name a decision of the project".to_owned(),
        ));
    }
    let topic = kept.source.and_then(|source| source.topic);
    if let Some(topic) = topic.filter(|topic| topic.always_asks()) {
        return Err(Refusal::Invalid(format!(
            "source must not be a decision about {}, which a person answers every time",
            topic.as_str()
        )));
    }
    if draft.replaces.is_some() {
        live_rule("replaces", kept.replaced)?;
    } else if kept.live_rules >= RULES_MAX {
        return Err(Refusal::LimitReached(format!(
            "A project keeps at most {RULES_MAX} live rules: replace or revoke one first"
        )));
    }

    Ok(Planned {
        answers_forecast: false,
        basis: DecisionBasis::Rule,
        choice,
        options: Vec::new(),
        question,
        reason: None,
        source_seq: draft.source,
        topic,
        undo: None,
    })
}

/// Decides revoking `rule` as the member that `owner` says is the project's
/// owner. Returns the rule, whose question is the body of the `rule_revoked`.
///
/// # Errors
///
/// Refuses as [`Refusal::NotOwner`] for any member but the owner, and then as
/// [`Refusal::Invalid`] unless `rule` is a live rule.
pub fn plan_revoke(owner: bool, rule: Option<&DecisionRecord>) -> Result<&DecisionRecord, Refusal> {
    if !owner {
        return Err(Refusal::NotOwner);
    }

    live_rule("rule", rule)
}

/// Decides setting whether agents decide in a project to `on`, as the member
/// that `owner` says is its owner, when it is `current` now. Returns the body
/// of the `agents_decide_set`, or `None` when nothing changes.
///
/// # Errors
///
/// Refuses as [`Refusal::NotOwner`] for any member but the owner.
pub fn plan_agents_decide(
    owner: bool,
    current: bool,
    on: bool,
) -> Result<Option<&'static str>, Refusal> {
    if !owner {
        return Err(Refusal::NotOwner);
    }

    Ok((current != on).then_some(if on { "on" } else { "off" }))
}

/// Returns whether the decision that settles a task's forecast `was` still
/// settles it as `now`. An agent's does while a person is not needed and the
/// question, its kind, and its topic stay the same. A person's answer, which
/// the task then has as `recorded`, is older than the changed forecast, so it
/// does not.
pub fn stays_settled(
    recorded: Option<&HumanInputRecorded>,
    was: Option<&HumanInput>,
    now: &HumanInput,
) -> bool {
    recorded.is_none()
        && now.level != Level::None
        && !human_input::needs_person(now.level, now.kind, now.topic)
        && was.is_some_and(|was| {
            (was.what.as_deref(), was.kind, was.topic) == (now.what.as_deref(), now.kind, now.topic)
        })
}

/// Returns the question and the topic of the forecast an agent settles.
fn settled_question(asked: Asked<'_>) -> Result<(String, Option<Topic>), Refusal> {
    let refused = |why: &str| Err(Refusal::NotDecidable(why.to_owned()));
    if !asked.agents_decide {
        return refused(
            "Agents do not decide in this project, so a person answers the task's question",
        );
    }
    let Some((forecast, what)) = asked
        .forecast
        .and_then(|forecast| Some((forecast, forecast.what.as_ref()?)))
    else {
        return refused("The task's forecast asks no question");
    };
    if human_input::needs_person(forecast.level, forecast.kind, forecast.topic) {
        return refused("Only a person answers the task's question");
    }
    if asked.recorded.is_some() {
        return refused("The task has a recorded answer, which no agent's decision replaces");
    }

    Ok((what.clone(), forecast.topic))
}

/// Returns `rule` when it is a live rule, which `field` names.
fn live_rule<'rule>(
    field: &str,
    rule: Option<&'rule DecisionRecord>,
) -> Result<&'rule DecisionRecord, Refusal> {
    rule.filter(|rule| rule.basis == DecisionBasis::Rule && rule.ended_seq.is_none())
        .ok_or_else(|| Refusal::Invalid(format!("{field} must name a live rule of the project")))
}

/// Returns `question` cleaned to one line.
fn checked_question(question: &str) -> Result<String, Refusal> {
    within(
        "question",
        text::line(question),
        DECISION_QUESTION_MAX_CHARS,
    )
}

/// Returns the text `value` of `field` cleaned as a note is.
fn checked(field: &str, value: &str, max: usize) -> Result<String, Refusal> {
    within(field, text::text(value), max)
}

/// Returns `value` when it has 1 to `max` characters.
fn within(field: &str, value: String, max: usize) -> Result<String, Refusal> {
    if !(1..=max).contains(&value.chars().count()) {
        return Err(Refusal::Invalid(format!(
            "{field} must be 1 to {max} characters"
        )));
    }

    Ok(value)
}

#[cfg(test)]
#[path = "decision_record_test.rs"]
mod tests;
