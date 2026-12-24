//! The rules of a task's human-input forecast and of the input a person
//! records for it, which Sync's stores and its readers
//! both decide by.
//!
//! A forecast says, when a task is filed, what input it will need from a
//! person, and a recorded input is the person's answer. A task that has no
//! forecast is unset, which is not the same as `none`.

use serde::{Deserialize, Serialize};

use crate::limit::{HUMAN_INPUT_TEXT_MAX_CHARS, HUMAN_INPUT_WHAT_MAX_CHARS};
use crate::model::{Blocked, HumanInput, HumanInputRecorded, TaskKind, Wait};
use crate::text;

/// How likely a task is to need a person's input.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// No person's input is needed.
    None,
    /// It may be needed.
    Likely,
    /// It will be needed.
    Certain,
    /// It is needed, and only a person's recorded input lets the work on.
    Required,
}

impl Level {
    /// Returns the level's name, as it is serialized and stored.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Likely => "likely",
            Self::Certain => "certain",
            Self::Required => "required",
        }
    }

    /// Returns the level `name` names, as [`Level::as_str`] spells it.
    pub fn parse(name: &str) -> Option<Self> {
        [Self::None, Self::Likely, Self::Certain, Self::Required]
            .into_iter()
            .find(|level| level.as_str() == name)
    }
}

/// What kind of input a task needs.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A choice only a person makes.
    Decision,
    /// Access, a key, or a permission only a person grants.
    Access,
    /// An action only a person performs.
    ManualAction,
    /// A person's approval.
    Approval,
}

impl Kind {
    /// Returns the kind's name, as it is serialized and stored.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::Access => "access",
            Self::ManualAction => "manual_action",
            Self::Approval => "approval",
        }
    }

    /// Returns the kind `name` names, as [`Kind::as_str`] spells it.
    pub fn parse(name: &str) -> Option<Self> {
        [
            Self::Decision,
            Self::Access,
            Self::ManualAction,
            Self::Approval,
        ]
        .into_iter()
        .find(|kind| kind.as_str() == name)
    }
}

/// When in a task's work the input is needed.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum When {
    /// Before any session starts the task.
    BeforeStart,
    /// In the middle of the work.
    MidWork,
    /// When the work lands, before the task is finished.
    AtLanding,
}

impl When {
    /// Returns the moment's name, as it is serialized and stored.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BeforeStart => "before_start",
            Self::MidWork => "mid_work",
            Self::AtLanding => "at_landing",
        }
    }

    /// Returns the moment `name` names, as [`When::as_str`] spells it.
    pub fn parse(name: &str) -> Option<Self> {
        [Self::BeforeStart, Self::MidWork, Self::AtLanding]
            .into_iter()
            .find(|when| when.as_str() == name)
    }

    /// Returns the moment as an event's body words it.
    pub fn words(self) -> &'static str {
        match self {
            Self::BeforeStart => "before start",
            Self::MidWork => "mid-work",
            Self::AtLanding => "at landing",
        }
    }
}

/// What a forecast's question is about, one of a fixed set so that a later
/// standing decision can answer by topic alone.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Topic {
    /// A reviewed, green pull request lands.
    Merge,
    /// A stale task is taken from its holder.
    Takeover,
    /// A pin moves or a dependency updates.
    DependencyBump,
    /// Stored data that cannot be rebuilt is deleted: not a cache, build
    /// output, or test data.
    DataDeletion,
    /// Money is spent.
    Spending,
    /// A release, or a deploy outside the normal pipeline.
    Release,
    /// A public interface changes incompatibly.
    PublicApiBreak,
}

impl Topic {
    /// Every topic, in the order a status lists them.
    pub const ALL: [Self; 7] = [
        Self::Merge,
        Self::Takeover,
        Self::DependencyBump,
        Self::DataDeletion,
        Self::Spending,
        Self::Release,
        Self::PublicApiBreak,
    ];

    /// Returns the topic's name, as it is serialized and stored.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Takeover => "takeover",
            Self::DependencyBump => "dependency_bump",
            Self::DataDeletion => "data_deletion",
            Self::Spending => "spending",
            Self::Release => "release",
            Self::PublicApiBreak => "public_api_break",
        }
    }

    /// Returns the topic `name` names, as [`Topic::as_str`] spells it.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|topic| topic.as_str() == name)
    }

    /// Returns whether a person always answers the topic, so that no
    /// standing decision may: data deletion, spending, releases, and breaks
    /// of a public interface.
    pub fn always_asks(self) -> bool {
        matches!(
            self,
            Self::DataDeletion | Self::Spending | Self::Release | Self::PublicApiBreak
        )
    }
}

/// Returns whether only a person answers a forecast of `level`, `kind`, and
/// `topic`. One above `none` is a person's when its kind is
/// [`Kind::Access`] or [`Kind::ManualAction`], when its topic is one that
/// [`Topic::always_asks`] names, or when its level is [`Level::Required`].
/// The kind [`Kind::Approval`] alone does not make it one.
pub fn needs_person(level: Level, kind: Option<Kind>, topic: Option<Topic>) -> bool {
    match level {
        Level::None => false,
        Level::Required => true,
        Level::Likely | Level::Certain => {
            matches!(kind, Some(Kind::Access | Kind::ManualAction))
                || topic.is_some_and(Topic::always_asks)
        }
    }
}

/// A forecast of the input a task needs, as a caller states it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Forecast {
    /// What kind of input it is; left out for the level `none`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<Kind>,
    /// How likely the task is to need input.
    pub level: Level,
    /// The question, the access, or the action, one line of at most
    /// [`HUMAN_INPUT_WHAT_MAX_CHARS`] characters of plain text; left out for
    /// the level `none`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub what: Option<String>,
    /// What the question is about; optional, and left out for the level
    /// `none`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<Topic>,
    /// When the input is needed; left out for the level `none`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<When>,
}

/// What an allowed change of a forecast stores, and the body of its
/// `task_human_input_set`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Set {
    /// The event's body: the forecast, and the level it replaced.
    pub body: String,
    /// The forecast the task has after the change.
    pub forecast: HumanInput,
}

impl Forecast {
    /// Returns the forecast of the level `none`, which takes no other
    /// field.
    pub fn none() -> Self {
        Self {
            kind: None,
            level: Level::None,
            what: None,
            topic: None,
            when: None,
        }
    }

    /// Returns the forecast with its `what` cleaned as a block's reason is.
    ///
    /// # Errors
    ///
    /// Returns the refusal's text, which names `human_input`, for the level
    /// `none` with a kind, a moment, a `what`, or a topic, for another level
    /// that lacks one of them, for a `what` that is empty or longer than
    /// [`HUMAN_INPUT_WHAT_MAX_CHARS`], and for a `required` forecast due
    /// mid-work.
    pub fn checked(self) -> Result<Self, String> {
        if self.level == Level::None {
            return if self.kind.is_some()
                || self.when.is_some()
                || self.what.is_some()
                || self.topic.is_some()
            {
                Err("human_input with level none takes no kind, when, what, or topic".to_owned())
            } else {
                Ok(self)
            };
        }
        let (Some(kind), Some(when), Some(what)) = (self.kind, self.when, self.what.as_deref())
        else {
            return Err(format!(
                "human_input with level {} needs kind, when, and what",
                self.level.as_str()
            ));
        };
        let what = text::line(what);
        let length = what.chars().count();
        if length == 0 || length > HUMAN_INPUT_WHAT_MAX_CHARS {
            return Err(format!(
                "human_input what must be 1 to {HUMAN_INPUT_WHAT_MAX_CHARS} characters"
            ));
        }
        if self.level == Level::Required && when == When::MidWork {
            return Err(
                "human_input level required is due before_start or at_landing, not mid_work: \
                 forecast it as certain, or file it as a task of its own"
                    .to_owned(),
            );
        }

        Ok(Self {
            kind: Some(kind),
            level: self.level,
            what: Some(what),
            topic: self.topic,
            when: Some(when),
        })
    }

    /// Returns the forecast as a task keeps it, set at `set_at_ms`.
    pub fn at(self, set_at_ms: u64) -> HumanInput {
        HumanInput {
            kind: self.kind,
            level: self.level,
            set_at_ms,
            what: self.what,
            topic: self.topic,
            when: self.when,
        }
    }

    /// Returns the forecast as an event's body words it, such as
    /// `required, decision, before start: pick the model`, with its topic
    /// after the moment, as `required, approval, at landing, merge: land
    /// it`, or `none`.
    pub fn body(&self) -> String {
        match (self.kind, self.when, self.what.as_deref()) {
            (Some(kind), Some(when), Some(what)) if self.level != Level::None => format!(
                "{}, {}, {}{}: {what}",
                self.level.as_str(),
                kind.as_str(),
                when.words(),
                self.topic
                    .map_or_else(String::new, |topic| format!(", {}", topic.as_str()))
            ),
            _ => self.level.as_str().to_owned(),
        }
    }

    /// Returns the forecast as a read words it, such as
    /// `required decision before start: pick the model`, with its topic
    /// after the moment, as `required approval at landing merge: land it`,
    /// or `none`.
    pub fn words(&self) -> String {
        match (self.kind, self.when, self.what.as_deref()) {
            (Some(kind), Some(when), Some(what)) if self.level != Level::None => format!(
                "{} {} {}{}: {what}",
                self.level.as_str(),
                kind.as_str(),
                when.words(),
                self.topic
                    .map_or_else(String::new, |topic| format!(" {}", topic.as_str()))
            ),
            _ => self.level.as_str().to_owned(),
        }
    }

    /// Decides setting this forecast, already [`Forecast::checked`], on a
    /// task whose forecast is `current`, at `at_ms`. Returns `None` when the
    /// task has it already, which changes nothing and keeps the time it was
    /// set.
    pub fn decide(&self, current: Option<&HumanInput>, at_ms: u64) -> Option<Set> {
        let was = current.map(HumanInput::forecast);
        if was.as_ref() == Some(self) {
            return None;
        }
        let body = match &was {
            Some(was) => format!("{}, was {}", self.body(), was.level.as_str()),
            None => self.body(),
        };

        Some(Set {
            body,
            forecast: self.clone().at(at_ms),
        })
    }
}

impl HumanInput {
    /// Returns the forecast without the time it was set.
    pub fn forecast(&self) -> Forecast {
        Forecast {
            kind: self.kind,
            level: self.level,
            what: self.what.clone(),
            topic: self.topic,
            when: self.when,
        }
    }
}

/// Checks that a task of `kind` created over MCP names its human-input
/// `forecast`: a task or a bug must, and a checkpoint may lack it.
///
/// # Errors
///
/// Returns the refusal's text, which names `human_input` and says what to
/// send when no person's input is needed.
pub fn require(kind: TaskKind, forecast: Option<&Forecast>) -> Result<(), String> {
    if kind == TaskKind::Checkpoint || forecast.is_some() {
        return Ok(());
    }

    Err(
        "human_input must be set for a task or bug: { \"level\": \"none\" } when no person's \
         input is needed"
            .to_owned(),
    )
}

/// Returns the text of a person's input cleaned as a note is.
///
/// # Errors
///
/// Returns the refusal's text, which names `text`, for one that is empty or
/// longer than [`HUMAN_INPUT_TEXT_MAX_CHARS`].
pub fn answer(value: &str) -> Result<String, String> {
    let text = text::text(value);
    let length = text.chars().count();
    if length == 0 || length > HUMAN_INPUT_TEXT_MAX_CHARS {
        return Err(format!(
            "text must be 1 to {HUMAN_INPUT_TEXT_MAX_CHARS} characters"
        ));
    }

    Ok(text)
}

/// Returns whether `recorded` answers the question `forecast` asks now. A
/// task keeps a person's answer when its forecast changes, so that answer
/// counts only when it is no older than the forecast. A standing decision's
/// carries the time the decision was set, and counts for every question of its
/// topic and no other.
pub fn answers_forecast(recorded: &HumanInputRecorded, forecast: &HumanInput) -> bool {
    match recorded.topic {
        Some(topic) => forecast.topic == Some(topic),
        None => recorded.at_ms >= forecast.set_at_ms,
    }
}

/// Returns whether a `required` forecast due `when` that has no recorded
/// input gates the task: `before_start` refuses a claim and `at_landing` a
/// finish. A person's answer recorded at any time lifts the gate, whatever the
/// forecast became after it. A standing decision's lifts it only while the
/// forecast names the decision's topic: a store withdraws one that is
/// [`crate::decision::outdated`].
pub fn gates(
    forecast: Option<&HumanInput>,
    recorded: Option<&HumanInputRecorded>,
    when: When,
) -> bool {
    recorded.is_none()
        && forecast.is_some_and(|forecast| {
            forecast.level == Level::Required && forecast.when == Some(when)
        })
}

/// Returns the block of a task that a `required` forecast gates before
/// start, which a store derives and keeps nowhere: the caller has checked
/// that the task is open and that no session holds it.
pub fn gate_block(
    forecast: Option<&HumanInput>,
    recorded: Option<&HumanInputRecorded>,
) -> Option<Blocked> {
    if !gates(forecast, recorded, When::BeforeStart) {
        return None;
    }
    let forecast = forecast?;

    Some(Blocked {
        reason: format!(
            "waiting for a person's input: {}",
            forecast.what.as_deref().unwrap_or_default()
        ),
        since_ms: forecast.set_at_ms,
        waits_on: Wait::Outside,
        check_at_ms: None,
    })
}

/// Returns the text of a refusal that names the forecast's `what` and the
/// `page` of task `number` where a person can answer, and tells a session to
/// ask its user and record the answer with `record_input`; the page is the
/// other way to record the input: the task needs it before it starts, or,
/// when `when` is `at_landing`, before it is finished.
pub fn required_message(number: u64, what: &str, when: When, page: &str) -> String {
    match when {
        When::AtLanding => format!(
            "#{number} needs a person's input before it is finished: {what}. Ask your user and \
             record their answer with record_input, in their words and never one of your own, or \
             they answer it on its page, {page}. Nothing changed and the claim stays held."
        ),
        When::BeforeStart | When::MidWork => format!(
            "#{number} needs a person's input before it starts: {what}. Ask your user and record \
             their answer with record_input, in their words and never one of your own, or they \
             answer it on its page, {page}. Nothing changed."
        ),
    }
}

/// Returns whether an open task whose forecast is `current` takes a
/// person's input: one that is unset or `none` takes none.
pub fn takes_answer(current: Option<&HumanInput>) -> bool {
    current.is_some_and(|forecast| forecast.level != Level::None)
}

#[cfg(test)]
#[path = "human_input_person_test.rs"]
mod person_tests;
#[cfg(test)]
#[path = "human_input_test.rs"]
mod tests;
