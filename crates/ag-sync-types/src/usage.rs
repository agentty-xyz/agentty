//! A task's usage: the tokens, time, and memory its work took, as the
//! programs that counted them report it, and the rules every store and reader
//! computes alike: which report is taken, which one it may replace, and what
//! a task's reports add up to.
//!
//! Sync measures nothing and checks no figure against anything else. A figure
//! that no report states is unknown, which is never 0. A report gives the
//! totals of one source so far and replaces the source's earlier report as a
//! whole, so repeating one changes nothing. Usage is no event of the task's
//! history.

use serde::{Deserialize, Serialize};

use crate::limit::{
    USAGE_AMOUNT_MAX, USAGE_CLOCK_SKEW_MINUTES, USAGE_CLOCK_SKEW_MS, USAGE_MODEL_MAX_CHARS,
    USAGE_MODEL_PUNCTUATION, USAGE_NAME_MAX_CHARS, USAGE_NAME_PUNCTUATION, USAGE_TOKENS_MAX,
};
use crate::model::Actor;

/// How a report's figures came about, as its reporter says.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    /// A program counted them.
    Measured,
    /// At least one of them is an estimate.
    Estimated,
}

impl Basis {
    /// Returns the name a store keeps: the one the JSON form uses.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Measured => "measured",
            Self::Estimated => "estimated",
        }
    }

    /// Returns the basis `text` names, as [`Basis::as_str`] spells it.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        [Self::Measured, Self::Estimated]
            .into_iter()
            .find(|basis| basis.as_str() == text)
    }
}

/// The figures of a report, each left out when the reporter does not know
/// it.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Figures {
    /// Seconds the run was working, its tools included, at most
    /// [`USAGE_AMOUNT_MAX`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_seconds: Option<u64>,
    /// The part of `input_tokens` served from a cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<u64>,
    /// Processor time of the commands the run started, over all cores, at
    /// most [`USAGE_AMOUNT_MAX`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_seconds: Option<u64>,
    /// All input tokens, the cached part included, at most
    /// [`USAGE_TOKENS_MAX`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    /// The average memory those commands held, in gigabytes, times the
    /// seconds they held it, at most [`USAGE_AMOUNT_MAX`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_gb_seconds: Option<u64>,
    /// All output tokens, reasoning the output does not show included, at
    /// most [`USAGE_TOKENS_MAX`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
}

impl Figures {
    /// Returns the first rule the figures break, naming the field, if any.
    fn check(&self) -> Result<(), String> {
        let stated = [
            ("input_tokens", self.input_tokens, USAGE_TOKENS_MAX),
            (
                "cached_input_tokens",
                self.cached_input_tokens,
                USAGE_TOKENS_MAX,
            ),
            ("output_tokens", self.output_tokens, USAGE_TOKENS_MAX),
            ("active_seconds", self.active_seconds, USAGE_AMOUNT_MAX),
            ("cpu_seconds", self.cpu_seconds, USAGE_AMOUNT_MAX),
            (
                "memory_gb_seconds",
                self.memory_gb_seconds,
                USAGE_AMOUNT_MAX,
            ),
        ];
        if stated.iter().all(|(_, figure, _)| figure.is_none()) {
            let fields = stated.map(|(field, ..)| field).join(", ");

            return Err(format!("a usage report needs at least one of {fields}"));
        }
        for (field, figure, max) in stated {
            if figure.is_some_and(|figure| figure > max) {
                return Err(format!("{field} must be at most {max}"));
            }
        }
        if let (Some(cached), Some(input)) = (self.cached_input_tokens, self.input_tokens)
            && cached > input
        {
            return Err(
                "cached_input_tokens must be at most input_tokens, which includes the cached part"
                    .to_owned(),
            );
        }

        Ok(())
    }
}

/// What a program reports of one source: the totals of one run on a task so
/// far.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UsageReport {
    /// The time up to which the figures count, in Unix epoch milliseconds,
    /// if the reporter says, judged by [`check_as_of`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of_ms: Option<u64>,
    /// How the figures came about; none when the reporter does not state it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub basis: Option<Basis>,
    /// What the run used.
    pub figures: Figures,
    /// What the run was for, such as `build`; several sources may share one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The program that counted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measured_by: Option<String>,
    /// The model the run used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The ID of the run, unique among the reporter's sources on the task,
    /// letter case included.
    pub source: String,
}

impl UsageReport {
    /// Checks every rule of the report that needs neither a clock nor the
    /// source's earlier report, which [`check_as_of`] takes.
    ///
    /// # Errors
    ///
    /// Returns the refusal's message, which names the field, for:
    ///
    /// - a `source`, `label`, or `measured_by` that is not 1 to
    ///   [`USAGE_NAME_MAX_CHARS`] ASCII letters, digits, and characters of
    ///   [`USAGE_NAME_PUNCTUATION`], starting with a letter or a digit;
    /// - a `model` that is not 1 to [`USAGE_MODEL_MAX_CHARS`] of them and of
    ///   [`USAGE_MODEL_PUNCTUATION`], starting alike;
    /// - figures that are all left out, a token figure above
    ///   [`USAGE_TOKENS_MAX`], another above [`USAGE_AMOUNT_MAX`], and
    ///   `cached_input_tokens` above `input_tokens`.
    pub fn check(&self) -> Result<(), String> {
        let names = [
            ("source", Some(&self.source)),
            ("label", self.label.as_ref()),
            ("measured_by", self.measured_by.as_ref()),
        ];
        for (field, name) in names {
            check_name(field, name, USAGE_NAME_MAX_CHARS, USAGE_NAME_PUNCTUATION)?;
        }
        check_name(
            "model",
            self.model.as_ref(),
            USAGE_MODEL_MAX_CHARS,
            USAGE_MODEL_PUNCTUATION,
        )?;

        self.figures.check()
    }
}

/// Returns an error naming `field` unless `name` is left out or is 1 to `max`
/// ASCII letters, digits, and characters of `punctuation`, starting with a
/// letter or a digit.
fn check_name(
    field: &str,
    name: Option<&String>,
    max: usize,
    punctuation: &str,
) -> Result<(), String> {
    let allowed =
        |character: char| character.is_ascii_alphanumeric() || punctuation.contains(character);
    let is_valid = name.is_none_or(|name| {
        name.len() <= max
            && name.starts_with(|first: char| first.is_ascii_alphanumeric())
            && name.chars().all(allowed)
    });
    if !is_valid {
        let listed: Vec<String> = punctuation.chars().map(String::from).collect();

        return Err(format!(
            "{field} must be 1 to {max} ASCII letters, digits, and any of {}, starting with a \
             letter or a digit",
            listed.join(" ")
        ));
    }

    Ok(())
}

/// Decides whether a report whose `as_of_ms` is `as_of_ms`, arriving at
/// `now_ms`, may replace the source's earlier report, whose own is
/// `earlier_ms`: none when the source has no earlier report or that one left
/// it out. A report that leaves it out is always taken, and so is one of the
/// same time.
///
/// # Errors
///
/// Returns the refusal's message, which names the field, for a time more than
/// [`USAGE_CLOCK_SKEW_MS`] after `now_ms`, and for one before `earlier_ms`.
pub fn check_as_of(
    as_of_ms: Option<u64>,
    earlier_ms: Option<u64>,
    now_ms: u64,
) -> Result<(), String> {
    let Some(as_of_ms) = as_of_ms else {
        return Ok(());
    };
    if as_of_ms > now_ms.saturating_add(USAGE_CLOCK_SKEW_MS) {
        return Err(format!(
            "as_of_ms must be at most {USAGE_CLOCK_SKEW_MINUTES} minutes ahead of the server's \
             clock, which reads {now_ms}"
        ));
    }
    if let Some(earlier_ms) = earlier_ms.filter(|earlier_ms| as_of_ms < *earlier_ms) {
        return Err(format!(
            "as_of_ms must not be before {earlier_ms}, the as_of_ms of the report this source \
             already has; that report stays, so send only newer figures"
        ));
    }

    Ok(())
}

/// A source's report as Sync keeps and answers it: the latest one its
/// reporter sent.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SourceUsage {
    /// What the reporter sent.
    pub report: UsageReport,
    /// When Sync took the report, in Unix epoch milliseconds.
    pub reported_at_ms: u64,
    /// The account that sent it. With the report's `source`, it names one
    /// report of the task.
    pub reporter: Actor,
}

/// What a task's sources reported of one figure. It covers only those
/// sources, so the sum reads as "at least".
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Total {
    /// How many of `sources` state an estimated basis.
    pub estimated: u64,
    /// How many sources reported the figure, at least one.
    pub sources: u64,
    /// The figures added up.
    pub sum: u64,
    /// How many of `sources` state no basis.
    pub unstated: u64,
}

impl Total {
    /// Returns `total` with one more source's `figure` of `basis`.
    fn add(total: Option<Self>, figure: u64, basis: Option<Basis>) -> Self {
        let total = total.unwrap_or(Self {
            estimated: 0,
            sources: 0,
            sum: 0,
            unstated: 0,
        });

        Self {
            estimated: total.estimated + u64::from(basis == Some(Basis::Estimated)),
            sources: total.sources + 1,
            sum: total.sum.saturating_add(figure),
            unstated: total.unstated + u64::from(basis.is_none()),
        }
    }
}

/// What a task's sources add up to, each figure on its own. A figure that no
/// source reported is none: unknown, not 0.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Totals {
    /// The total of [`Figures::active_seconds`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_seconds: Option<Total>,
    /// The total of [`Figures::cached_input_tokens`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<Total>,
    /// The total of [`Figures::cpu_seconds`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_seconds: Option<Total>,
    /// The total of [`Figures::input_tokens`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<Total>,
    /// The total of [`Figures::memory_gb_seconds`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_gb_seconds: Option<Total>,
    /// The total of [`Figures::output_tokens`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<Total>,
}

impl Totals {
    /// Returns the totals of `sources`, the reports of one task.
    #[must_use]
    pub fn of(sources: &[SourceUsage]) -> Self {
        let total = |figure: fn(&Figures) -> Option<u64>| {
            sources
                .iter()
                .filter_map(|source| {
                    figure(&source.report.figures).map(|figure| (figure, source.report.basis))
                })
                .fold(None, |total, (figure, basis)| {
                    Some(Total::add(total, figure, basis))
                })
        };

        Self {
            active_seconds: total(|figures| figures.active_seconds),
            cached_input_tokens: total(|figures| figures.cached_input_tokens),
            cpu_seconds: total(|figures| figures.cpu_seconds),
            input_tokens: total(|figures| figures.input_tokens),
            memory_gb_seconds: total(|figures| figures.memory_gb_seconds),
            output_tokens: total(|figures| figures.output_tokens),
        }
    }
}

/// What a milestone's tasks reported of one figure.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MilestoneTotal {
    /// How many of the milestone's tasks reported the figure, at least one.
    pub tasks: u64,
    /// The [`Totals`] of those tasks for the figure, added up.
    pub total: Total,
}

impl MilestoneTotal {
    /// Returns `milestone` with one more task's total of the figure, if it
    /// reported any.
    fn add(milestone: Option<Self>, task: Option<Total>) -> Option<Self> {
        let Some(task) = task else {
            return milestone;
        };
        let Some(milestone) = milestone else {
            return Some(Self {
                tasks: 1,
                total: task,
            });
        };
        let total = milestone.total;

        Some(Self {
            tasks: milestone.tasks + 1,
            total: Total {
                estimated: total.estimated + task.estimated,
                sources: total.sources + task.sources,
                sum: total.sum.saturating_add(task.sum),
                unstated: total.unstated + task.unstated,
            },
        })
    }
}

/// What the tasks of a milestone reported of their usage: their [`Totals`]
/// added up, each figure on its own, beside how many tasks the milestone has.
/// A figure that no task reported is none: unknown, not 0.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct MilestoneUsage {
    /// The total of [`Figures::active_seconds`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_seconds: Option<MilestoneTotal>,
    /// The total of [`Figures::cached_input_tokens`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<MilestoneTotal>,
    /// The total of [`Figures::cpu_seconds`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_seconds: Option<MilestoneTotal>,
    /// The total of [`Figures::input_tokens`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<MilestoneTotal>,
    /// The total of [`Figures::memory_gb_seconds`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_gb_seconds: Option<MilestoneTotal>,
    /// The total of [`Figures::output_tokens`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<MilestoneTotal>,
    /// How many tasks the milestone has, whatever their state and whether or
    /// not they reported usage.
    pub tasks: u64,
}

impl MilestoneUsage {
    /// Returns the usage of a milestone that has `tasks` tasks, from the
    /// reports of each: one item of `reports` per task, where a task without
    /// a report may be left out.
    #[must_use]
    pub fn of<'reports>(
        tasks: u64,
        reports: impl IntoIterator<Item = &'reports [SourceUsage]>,
    ) -> Self {
        let none = Self {
            tasks,
            ..Self::default()
        };

        reports.into_iter().map(Totals::of).fold(none, Self::add)
    }

    /// Returns the usage with one more task's `totals`.
    fn add(self, totals: Totals) -> Self {
        let add = MilestoneTotal::add;

        Self {
            active_seconds: add(self.active_seconds, totals.active_seconds),
            cached_input_tokens: add(self.cached_input_tokens, totals.cached_input_tokens),
            cpu_seconds: add(self.cpu_seconds, totals.cpu_seconds),
            input_tokens: add(self.input_tokens, totals.input_tokens),
            memory_gb_seconds: add(self.memory_gb_seconds, totals.memory_gb_seconds),
            output_tokens: add(self.output_tokens, totals.output_tokens),
            tasks: self.tasks,
        }
    }
}

#[cfg(test)]
#[path = "usage_test.rs"]
mod tests;
