//! What a planner answers: the typed proposal a model ends with, the JSON
//! schema the answer must match, and the check that turns an answer into a
//! [`Proposal`], which a model-backed [`Planner`](crate::planner::Planner)
//! applies to what the model returned.

use ag_sync_types::human_input::{Forecast, Kind, Level, When};
use ag_sync_types::model::{TaskKind, TaskLink};
use ag_sync_types::proposal::{NewMilestone, Proposal, ProposedMilestone, ProposedTask};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::planner::PlanFailure;

/// Returns the proposal that the JSON `answer` states, unchecked: the worker
/// checks it against the project.
///
/// # Errors
///
/// Returns a retryable [`PlanFailure`] with a fixed reason when `answer` does
/// not match [`proposal_schema_value`], or names both or neither of an
/// existing and a new milestone.
pub fn proposal_from_answer(answer: Value) -> Result<Proposal, PlanFailure> {
    serde_json::from_value::<Planned>(answer)
        .map_err(|_| PlanFailure {
            reason: "The planner's answer did not match the schema".to_owned(),
            retryable: true,
        })?
        .into_proposal()
}

/// What the model answers, flat so that a provider's strict structured
/// output accepts its schema: every property is required, and an absent one
/// is `null` or empty.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Planned {
    existing_milestone: Option<u64>,
    new_milestone_acceptance_criteria: Vec<String>,
    new_milestone_depends_on: Vec<u64>,
    new_milestone_goal: Option<String>,
    new_milestone_title: Option<String>,
    questions: Vec<String>,
    tasks: Vec<PlannedTask>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlannedTask {
    acceptance_criteria: Vec<String>,
    brief: String,
    depends_on: Vec<u64>,
    depends_on_new: Vec<u64>,
    human_input: PlannedForecast,
    kind: TaskKind,
    links: Vec<TaskLink>,
    repository: Option<String>,
    title: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlannedForecast {
    kind: Option<Kind>,
    level: Level,
    what: Option<String>,
    when: Option<When>,
}

impl Planned {
    /// Returns the proposal the answer states. It is unchecked: the worker
    /// checks it against the project.
    fn into_proposal(self) -> Result<Proposal, PlanFailure> {
        let milestone = match (self.existing_milestone, self.new_milestone_title) {
            (Some(number), None) => ProposedMilestone::Existing(number),
            (None, Some(title)) => ProposedMilestone::New(NewMilestone {
                acceptance_criteria: self.new_milestone_acceptance_criteria,
                depends_on: self.new_milestone_depends_on,
                goal: self.new_milestone_goal.unwrap_or_default(),
                title,
            }),
            _ => {
                return Err(PlanFailure {
                    reason: "The planner named both or neither of an existing and a new milestone"
                        .to_owned(),
                    retryable: true,
                });
            }
        };

        Ok(Proposal {
            milestone,
            questions: self.questions,
            tasks: self
                .tasks
                .into_iter()
                .map(|task| ProposedTask {
                    acceptance_criteria: task.acceptance_criteria,
                    brief: task.brief,
                    depends_on: task.depends_on,
                    depends_on_new: task.depends_on_new,
                    human_input: Some(Forecast {
                        kind: task.human_input.kind,
                        level: task.human_input.level,
                        topic: None,
                        what: task.human_input.what,
                        when: task.human_input.when,
                    }),
                    kind: task.kind,
                    links: task.links,
                    repository: task.repository,
                    title: task.title,
                })
                .collect(),
        })
    }
}

/// Returns the JSON schema every planner answer must match: every property
/// required, absent values as `null` or empty lists, so the provider's strict
/// structured output accepts it.
pub fn proposal_schema_value() -> Value {
    let strings = json!({ "type": "array", "items": { "type": "string" } });
    let numbers = json!({ "type": "array", "items": { "type": "integer", "minimum": 1 } });

    json!({
        "type": "object",
        "properties": {
            "existing_milestone": { "type": ["integer", "null"], "minimum": 1 },
            "new_milestone_title": { "type": ["string", "null"] },
            "new_milestone_goal": { "type": ["string", "null"] },
            "new_milestone_acceptance_criteria": strings,
            "new_milestone_depends_on": numbers,
            "questions": strings,
            "tasks": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "title": { "type": "string" },
                        "brief": { "type": "string" },
                        "acceptance_criteria": strings,
                        "kind": { "type": "string", "enum": ["task", "checkpoint"] },
                        "depends_on": numbers,
                        "depends_on_new": numbers,
                        "human_input": {
                            "type": "object",
                            "properties": {
                                "level": {
                                    "type": "string",
                                    "enum": ["none", "likely", "certain", "required"]
                                },
                                "kind": {
                                    "type": ["string", "null"],
                                    "enum": [
                                        "decision", "access", "manual_action", "approval", null
                                    ]
                                },
                                "what": { "type": ["string", "null"] },
                                "when": {
                                    "type": ["string", "null"],
                                    "enum": ["before_start", "mid_work", "at_landing", null]
                                }
                            },
                            "required": ["level", "kind", "what", "when"],
                            "additionalProperties": false
                        },
                        "repository": { "type": ["string", "null"] },
                        "links": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "label": { "type": ["string", "null"] },
                                    "target": { "type": "string" }
                                },
                                "required": ["label", "target"],
                                "additionalProperties": false
                            }
                        }
                    },
                    "required": [
                        "title", "brief", "acceptance_criteria", "kind", "depends_on",
                        "depends_on_new", "human_input", "repository", "links"
                    ],
                    "additionalProperties": false
                }
            }
        },
        "required": [
            "existing_milestone", "new_milestone_title", "new_milestone_goal",
            "new_milestone_acceptance_criteria", "new_milestone_depends_on", "questions", "tasks"
        ],
        "additionalProperties": false
    })
}

#[cfg(test)]
#[path = "answer_test.rs"]
mod tests;
