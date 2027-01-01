//! The rules of correcting a task's title, brief, acceptance criteria, and
//! human-input forecast, which both of Sync's stores decide by.
//!
//! A title can be corrected in any state, since renaming a closed task does
//! not reopen it; a brief, the acceptance criteria, and the forecast only
//! while the task is open. What leaves the task as it was changes nothing.

use crate::acceptance::Criteria;
use crate::human_input::{Forecast, Level, Set, answers_forecast, needs_person};
use crate::limit::{BRIEF_MAX_CHARS, TITLE_MAX_CHARS};
use crate::model::{HumanInput, HumanInputRecorded, Research};
use crate::research::{self, Edit};
use crate::text;

/// What a caller asks to correct, cleaned and in its limits: a title, a
/// brief, the acceptance criteria, the forecast, or several.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Request {
    /// The whole new list of acceptance criteria, cleaned; an empty list
    /// clears them.
    pub acceptance_criteria: Option<Vec<String>>,
    /// The new brief, cleaned.
    pub brief: Option<String>,
    /// The new human-input forecast, checked and cleaned.
    pub human_input: Option<Forecast>,
    /// Whether the request is an agent's, which never takes a question that
    /// [`needs_person`] names away from the person before they answered it,
    /// with `record_input` or on the task's page.
    pub keeps_person_only: bool,
    /// The change of the research task's fields, checked when the request is
    /// decided.
    pub research: Option<Edit>,
    /// The new title, cleaned.
    pub title: Option<String>,
}

/// What a task has now, which a request is decided against.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Current<'task> {
    /// The task's acceptance criteria.
    pub acceptance_criteria: &'task [String],
    /// The task's brief.
    pub brief: &'task str,
    /// The task's human-input forecast, if it has one.
    pub human_input: Option<&'task HumanInput>,
    /// The answer recorded for the task, if it has one.
    pub human_input_recorded: Option<&'task HumanInputRecorded>,
    /// The experiment of the task, if it is research.
    pub research: Option<&'task Research>,
    /// The task's title.
    pub title: &'task str,
}

/// What an allowed request changes, and the body of its `task_edited`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Change {
    /// The task's acceptance criteria after the change.
    pub acceptance_criteria: Vec<String>,
    /// The `task_edited` event's body: what changed, and the title a rename
    /// replaced. `None` when only the forecast changed, which appends no
    /// `task_edited`.
    pub body: Option<String>,
    /// The task's brief after the change.
    pub brief: String,
    /// The forecast to store, with the body of its `task_human_input_set`,
    /// when the request changes it.
    pub human_input: Option<Set>,
    /// The research task to store, when the request changes it.
    pub research: Option<Research>,
    /// The task's title after the change.
    pub title: String,
}

impl Request {
    /// Returns the request of `title`, `brief`, `acceptance_criteria`,
    /// `human_input`, and `research`, cleaned as at creation. A `research` that
    /// names no field counts as none.
    ///
    /// # Errors
    ///
    /// Returns the refusal's text for a request that names none of them, a
    /// title that is empty or longer than [`TITLE_MAX_CHARS`], a brief longer
    /// than [`BRIEF_MAX_CHARS`], a list [`Criteria::new`] refuses, and a
    /// forecast [`Forecast::checked`] refuses.
    pub fn new(
        title: Option<&str>,
        brief: Option<&str>,
        acceptance_criteria: Option<&[String]>,
        human_input: Option<Forecast>,
        research: Option<Edit>,
    ) -> Result<Self, String> {
        let research = research.filter(|edit| !edit.is_empty());
        if title.is_none()
            && brief.is_none()
            && acceptance_criteria.is_none()
            && human_input.is_none()
            && research.is_none()
        {
            return Err(
                "title, brief, acceptance_criteria, human_input, or research must be given: name \
                 what to correct"
                    .to_owned(),
            );
        }
        let title = title.map(text::line);
        if title
            .as_ref()
            .is_some_and(|title| title.is_empty() || title.chars().count() > TITLE_MAX_CHARS)
        {
            return Err(format!("title must be 1 to {TITLE_MAX_CHARS} characters"));
        }
        let brief = brief.map(text::text);
        if brief
            .as_ref()
            .is_some_and(|brief| brief.chars().count() > BRIEF_MAX_CHARS)
        {
            return Err(format!(
                "brief must be at most {BRIEF_MAX_CHARS} characters"
            ));
        }

        let acceptance_criteria = acceptance_criteria
            .map(|criteria| Criteria::new(criteria).map(Criteria::into_vec))
            .transpose()?;

        let human_input = human_input.map(Forecast::checked).transpose()?;

        Ok(Self {
            acceptance_criteria,
            brief,
            human_input,
            keeps_person_only: false,
            research,
            title,
        })
    }

    /// Returns the request as an agent makes it, which [`Request::decide`]
    /// refuses to let move an unanswered forecast out of those that only a
    /// person answers.
    #[must_use]
    pub fn keeping_person_only(self) -> Self {
        Self {
            keeps_person_only: true,
            ..self
        }
    }

    /// Decides the request for task `number`, which is `open` or closed and
    /// has `current`, at `at_ms`. Returns `None` when it leaves the task as
    /// it was.
    ///
    /// # Errors
    ///
    /// Returns the refusal's text, which names `research` for a research change
    /// of a task that is no research task and for a field [`Edit::apply`]
    /// refuses, and `brief`, `acceptance_criteria`, `human_input`, or
    /// `research`, for a change of any of them of a closed task, and, for a
    /// request that [`Request::keeping_person_only`] marks, for a change that
    /// takes a question away from the person who has not answered it, which
    /// says that their answer, recorded with `record_input` or on the task's
    /// page, is the way out.
    pub fn decide(
        &self,
        number: u64,
        current: Current<'_>,
        open: bool,
        at_ms: u64,
    ) -> Result<Option<Change>, String> {
        let renamed = self.title.as_deref().filter(|new| *new != current.title);
        let rewritten = self.brief.as_deref().filter(|new| *new != current.brief);
        let criteria = self
            .acceptance_criteria
            .as_deref()
            .filter(|new| *new != current.acceptance_criteria);
        let forecast = self
            .human_input
            .as_ref()
            .and_then(|new| new.decide(current.human_input, at_ms));
        let researched = self.decided_research(number, current.research)?;
        if !open {
            let closed: Vec<&str> = [
                rewritten.map(|_| "brief"),
                criteria.map(|_| "acceptance_criteria"),
                forecast.as_ref().map(|_| "human_input"),
                researched.as_ref().map(|_| "research"),
            ]
            .into_iter()
            .flatten()
            .collect();
            if !closed.is_empty() {
                return Err(format!(
                    "{} can change only while a task is open, and #{number} is closed: correct \
                     only its title, or file a follow-up with follows_up={number}",
                    closed.join(" and ")
                ));
            }
        }
        if let Some(set) = forecast.as_ref().filter(|_| self.keeps_person_only) {
            check_person_only(number, current, &set.forecast)?;
        }
        let research_parts = current
            .research
            .zip(researched.as_ref())
            .map_or_else(Vec::new, |(before, after)| {
                research::changed_fields(before, after)
            });
        let parts: Vec<&str> = [
            renamed.map(|_| "title"),
            rewritten.map(|_| "brief"),
            criteria.map(|_| "acceptance criteria"),
        ]
        .into_iter()
        .flatten()
        .chain(research_parts)
        .collect();
        let named = match parts.as_slice() {
            [] if forecast.is_none() => return Ok(None),
            [] => None,
            [only] => Some((*only).to_owned()),
            [first, last] => Some(format!("{first} and {last}")),
            [init @ .., last] => Some(format!("{}, and {last}", init.join(", "))),
        };
        let body = named.map(|named| match (renamed, parts.len()) {
            (None, _) => named,
            (Some(_), 1) => format!("title, was \"{}\"", current.title),
            (Some(_), _) => format!("{named}, title was \"{}\"", current.title),
        });

        Ok(Some(Change {
            acceptance_criteria: criteria.unwrap_or(current.acceptance_criteria).to_vec(),
            body,
            brief: rewritten.unwrap_or(current.brief).to_owned(),
            human_input: forecast,
            research: researched,
            title: renamed.unwrap_or(current.title).to_owned(),
        }))
    }

    /// Returns the research task the request's `research` makes of task
    /// `number`'s `current` one, or `None` when it leaves it as it is.
    ///
    /// # Errors
    ///
    /// Returns the refusal's text for a research change of a task that is no
    /// research task, and the text of [`Edit::apply`].
    fn decided_research(
        &self,
        number: u64,
        current: Option<&Research>,
    ) -> Result<Option<Research>, String> {
        let Some(edit) = &self.research else {
            return Ok(None);
        };
        let current = current.ok_or_else(|| {
            format!("research is for a research task only, and #{number} is not one: leave it out")
        })?;
        let changed = edit.apply(current)?;

        Ok((changed != *current).then_some(changed))
    }
}

/// Checks that an agent may replace the forecast `current` holds for task
/// `number` with `new`. A forecast that needs no person, or that a person
/// answered since it was set, takes any change; a standing decision's answer
/// is no person's. A `required` one takes only another `what`. Any other that
/// needs a person takes every change that still needs one, except to a topic
/// that a standing decision may answer, which would then answer for the
/// person.
///
/// # Errors
///
/// Returns the refusal's text, which names `human_input` and `record_input`.
fn check_person_only(number: u64, current: Current<'_>, new: &HumanInput) -> Result<(), String> {
    let Some(asked) = current
        .human_input
        .filter(|asked| needs_person(asked.level, asked.kind, asked.topic))
    else {
        return Ok(());
    };
    let answered = current
        .human_input_recorded
        .is_some_and(|recorded| recorded.topic.is_none() && answers_forecast(recorded, asked));
    if answered {
        return Ok(());
    }
    let answerable = new
        .topic
        .filter(|topic| !topic.always_asks() && asked.topic != Some(*topic));
    let limit = if asked.level == Level::Required {
        if (new.level, new.kind, new.topic, new.when)
            == (asked.level, asked.kind, asked.topic, asked.when)
        {
            return Ok(());
        }

        "has level required, so edit_task can correct only its what".to_owned()
    } else if !needs_person(new.level, new.kind, new.topic) {
        "asks what only a person answers, so edit_task cannot change its level, kind, or topic to \
         one that needs no person"
            .to_owned()
    } else if let Some(topic) = answerable {
        format!(
            "asks what only a person answers, so edit_task cannot change its topic to {}, which a \
             standing decision may answer,",
            topic.as_str()
        )
    } else {
        return Ok(());
    };

    Err(format!(
        "human_input of #{number} {limit} until a person's answer, given since the forecast last \
         changed, is recorded: ask your user and record their answer with record_input, in their \
         words and never one of your own, or they answer it on the task's page"
    ))
}

#[cfg(test)]
#[path = "edit_person_only_test.rs"]
mod person_only_tests;
#[cfg(test)]
#[path = "edit_test.rs"]
mod tests;
