//! The rules of a research task, a time-boxed experiment on a hypothesis that
//! ends in a recorded outcome, which Sync's stores and its readers both decide
//! by: what filing one needs, what finishing one needs, and when its time
//! box ends.
//!
//! A research task never lands: it has no acceptance criteria and no pull
//! request, and what it finds goes further only as tasks filed after it.

use serde::{Deserialize, Serialize};

use crate::human_input::{Forecast, When};
use crate::limit::{
    RESEARCH_HYPOTHESIS_MAX_CHARS, RESEARCH_OUT_OF_SCOPE_LINE_MAX_CHARS, RESEARCH_OUT_OF_SCOPE_MAX,
    RESEARCH_SIGNAL_MAX_CHARS, TIME_BOX_MAX_HOURS, TIME_BOX_MIN_HOURS,
};
use crate::link::is_pull_request;
use crate::model::{Research, ResearchOutcome, TaskKind};
use crate::{text, time_box};

/// The research fields of a creation, as a caller states them, before they
/// are checked: every field is optional so that a refusal can name the one
/// that is missing.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Draft {
    /// What the research task tests; see [`Research::hypothesis`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hypothesis: Option<String>,
    /// What the research task leaves out; see [`Research::out_of_scope`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub out_of_scope: Vec<String>,
    /// How the research task shows whether the hypothesis holds; see
    /// [`Research::signal`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
    /// How many whole hours the work may take; see
    /// [`Research::time_box_hours`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_box_hours: Option<u64>,
}

impl Draft {
    /// Returns the names of the fields the draft sets, in the order a
    /// refusal names them.
    fn set_fields(&self) -> Vec<&'static str> {
        [
            ("hypothesis", self.hypothesis.is_some()),
            ("signal", self.signal.is_some()),
            ("time_box_hours", self.time_box_hours.is_some()),
            ("out_of_scope", !self.out_of_scope.is_empty()),
        ]
        .into_iter()
        .filter_map(|(name, set)| set.then_some(name))
        .collect()
    }
}

/// Checks the creation of a task of `kind` with the research fields of
/// `draft`, the acceptance `criteria`, and the human-input `forecast` the
/// caller gave, and returns the research task to keep: `Some` for a research
/// task, whose text is cleaned as one line each, and `None` for every other
/// kind.
///
/// # Errors
///
/// Returns the refusal's text, which names the field first, for a research task
/// without a `hypothesis`, a `signal`, or `time_box_hours`; a `hypothesis` or
/// `signal` that is empty or longer than its limit once cleaned; a time box
/// outside [`TIME_BOX_MIN_HOURS`] to [`TIME_BOX_MAX_HOURS`]; an
/// `out_of_scope` of more than [`RESEARCH_OUT_OF_SCOPE_MAX`] lines or with a
/// line that is empty or longer than [`RESEARCH_OUT_OF_SCOPE_LINE_MAX_CHARS`];
/// acceptance criteria; and a forecast due at landing, which a research task
/// never reaches. For any other kind it refuses each research field set.
pub fn check_filing(
    kind: TaskKind,
    draft: &Draft,
    criteria: &[String],
    forecast: Option<&Forecast>,
) -> Result<Option<Research>, String> {
    if kind != TaskKind::Research {
        let set = draft.set_fields();
        if set.is_empty() {
            return Ok(None);
        }

        return Err(format!(
            "{} is for a research task only, and this is a {}: leave it out, or file it with \
             kind=research",
            set.join(", "),
            kind.as_str()
        ));
    }
    let research = checked(draft)?;
    if !criteria.is_empty() {
        return Err(
            "acceptance_criteria must be empty for a research task: its hypothesis and signal say \
             what done means"
                .to_owned(),
        );
    }
    if forecast.is_some_and(|forecast| forecast.when == Some(When::AtLanding)) {
        return Err(
            "human_input for a research task cannot be due at_landing: a research task never \
             lands; forecast it before_start or mid_work, or as none"
                .to_owned(),
        );
    }

    Ok(Some(research))
}

/// What a caller asks to change of a filed research task: each field it names
/// replaces the research task's, and the rest stay as they are.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Edit {
    /// The new hypothesis; see [`Research::hypothesis`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hypothesis: Option<String>,
    /// The whole new list of exclusions, where an empty list clears them; see
    /// [`Research::out_of_scope`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_of_scope: Option<Vec<String>>,
    /// The new signal; see [`Research::signal`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
    /// The new time box in whole hours; see [`Research::time_box_hours`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_box_hours: Option<u64>,
}

impl Edit {
    /// Returns whether the edit names no field.
    pub fn is_empty(&self) -> bool {
        self.hypothesis.is_none()
            && self.out_of_scope.is_none()
            && self.signal.is_none()
            && self.time_box_hours.is_none()
    }

    /// Returns the research task `current` with the fields of the edit
    /// replaced, checked and cleaned as at filing.
    ///
    /// # Errors
    ///
    /// Returns the refusal's text, which names the field first, for a field
    /// that [`check_filing`] refuses.
    pub fn apply(&self, current: &Research) -> Result<Research, String> {
        checked(&Draft {
            hypothesis: Some(
                self.hypothesis
                    .clone()
                    .unwrap_or_else(|| current.hypothesis.clone()),
            ),
            out_of_scope: self
                .out_of_scope
                .clone()
                .unwrap_or_else(|| current.out_of_scope.clone()),
            signal: Some(
                self.signal
                    .clone()
                    .unwrap_or_else(|| current.signal.clone()),
            ),
            time_box_hours: Some(self.time_box_hours.unwrap_or(current.time_box_hours)),
        })
    }
}

/// Returns the names of the fields in which `after` differs from `before`,
/// in the order a `task_edited` event lists them.
pub fn changed_fields(before: &Research, after: &Research) -> Vec<&'static str> {
    [
        ("hypothesis", before.hypothesis != after.hypothesis),
        ("signal", before.signal != after.signal),
        ("time box", before.time_box_hours != after.time_box_hours),
        ("out of scope", before.out_of_scope != after.out_of_scope),
    ]
    .into_iter()
    .filter_map(|(name, changed)| changed.then_some(name))
    .collect()
}

/// Returns the research task `draft` states, with its text cleaned as one line
/// each.
///
/// # Errors
///
/// Returns the refusal's text for the fields [`check_filing`] names.
fn checked(draft: &Draft) -> Result<Research, String> {
    let hypothesis = one_line(
        "hypothesis",
        draft.hypothesis.as_deref(),
        RESEARCH_HYPOTHESIS_MAX_CHARS,
        "what it tests",
    )?;
    let signal = one_line(
        "signal",
        draft.signal.as_deref(),
        RESEARCH_SIGNAL_MAX_CHARS,
        "how you will know",
    )?;
    let time_box_hours = draft.time_box_hours.ok_or_else(|| {
        format!(
            "time_box_hours must be set for a research task: whole hours, {TIME_BOX_MIN_HOURS} to \
             {TIME_BOX_MAX_HOURS}"
        )
    })?;
    if !(TIME_BOX_MIN_HOURS..=TIME_BOX_MAX_HOURS).contains(&time_box_hours) {
        return Err(format!(
            "time_box_hours must be {TIME_BOX_MIN_HOURS} to {TIME_BOX_MAX_HOURS} whole hours"
        ));
    }
    let out_of_scope = out_of_scope(&draft.out_of_scope)?;

    Ok(Research {
        hypothesis,
        out_of_scope,
        signal,
        time_box_hours,
    })
}

/// Returns `value`, the research task's `field`, cleaned as one line.
///
/// # Errors
///
/// Returns the refusal's text, which names `field`, for a value that is
/// missing, empty, or longer than `max` characters; `purpose` says what a
/// missing one is for.
fn one_line(field: &str, value: Option<&str>, max: usize, purpose: &str) -> Result<String, String> {
    let value = value
        .ok_or_else(|| format!("{field} must be set for a research task: one line, {purpose}"))?;

    text::bounded(field, text::line(value), 1, max)
}

/// Returns the lines of a research task's `out_of_scope`, each cleaned as one
/// line.
///
/// # Errors
///
/// Returns the refusal's text, which names `out_of_scope`, for more than
/// [`RESEARCH_OUT_OF_SCOPE_MAX`] lines and for a line, counted from 1, that is
/// empty or longer than [`RESEARCH_OUT_OF_SCOPE_LINE_MAX_CHARS`] once cleaned.
fn out_of_scope(lines: &[String]) -> Result<Vec<String>, String> {
    if lines.len() > RESEARCH_OUT_OF_SCOPE_MAX {
        return Err(format!(
            "out_of_scope must list at most {RESEARCH_OUT_OF_SCOPE_MAX} lines"
        ));
    }
    lines
        .iter()
        .zip(1..)
        .map(|(line, position): (&String, u64)| {
            text::bounded(
                &format!("out_of_scope: line {position}"),
                text::line(line),
                1,
                RESEARCH_OUT_OF_SCOPE_LINE_MAX_CHARS,
            )
        })
        .collect()
}

/// Checks the finish of task `number` of kind `kind` with `outcome` and
/// `result_url`: a research task needs an outcome and leads to no pull request,
/// and no other kind takes an outcome.
///
/// # Errors
///
/// Returns the refusal's text, which names the field first.
pub fn check_finish(
    number: u64,
    kind: TaskKind,
    outcome: Option<ResearchOutcome>,
    result_url: Option<&str>,
) -> Result<(), String> {
    if kind != TaskKind::Research {
        return if outcome.is_some() {
            Err(format!(
                "outcome is for a research task only, and #{number} is a {}: finish it without \
                 outcome",
                kind.as_str()
            ))
        } else {
            Ok(())
        };
    }
    if outcome.is_none() {
        return Err(format!(
            "outcome must be confirmed, refuted, or inconclusive to finish research #{number}: \
             say what the experiment found"
        ));
    }
    if result_url.is_some_and(is_pull_request) {
        return Err(format!(
            "result_url names a pull request, and research #{number} leads to none: give its \
             branch or no result_url"
        ));
    }

    Ok(())
}

/// Returns when a research task's time box of `hours` ends, in milliseconds
/// since the Unix epoch, counted from `first_claimed_at_ms`, the time the
/// research task was first claimed: [`time_box::ends_at`].
pub fn time_box_ends_at(first_claimed_at_ms: u64, hours: u64) -> u64 {
    time_box::ends_at(first_claimed_at_ms, hours)
}

#[cfg(test)]
#[path = "research_test.rs"]
mod tests;
