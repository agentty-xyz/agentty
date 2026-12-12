//! Builders for the scripted sessions: a call of one of the planner's tools,
//! and the final answer, which is a proposal in the flat shape the output
//! schema states.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

/// Returns a model reply that calls `tool` with `arguments`.
pub(crate) fn call(tool: &str, arguments: &Value, input_tokens: u64) -> ScriptedReply {
    ScriptedReply::tool_call(tool, arguments, input_tokens, 0)
}

/// One task of a scripted answer.
pub(crate) struct Planned {
    depends_on: Vec<u64>,
    depends_on_new: Vec<u64>,
    human_input: Value,
    kind: &'static str,
    repository: &'static str,
    title: String,
}

impl Planned {
    /// Returns an ordinary task `title`, done in `repository`, that needs no
    /// input from a person and depends on nothing.
    pub(crate) fn new(title: &str, repository: &'static str) -> Self {
        Self {
            depends_on: Vec::new(),
            depends_on_new: Vec::new(),
            human_input: json!({ "level": "none", "kind": null, "what": null, "when": null }),
            kind: "task",
            repository,
            title: title.to_owned(),
        }
    }

    /// Returns the task as a checkpoint.
    #[must_use]
    pub(crate) fn checkpoint(mut self) -> Self {
        self.kind = "checkpoint";

        self
    }

    /// Returns the task depending on the existing tasks `numbers`.
    #[must_use]
    pub(crate) fn after(mut self, numbers: &[u64]) -> Self {
        self.depends_on = numbers.to_vec();

        self
    }

    /// Returns the task depending on the earlier tasks of the answer at
    /// `positions`, counted from 1.
    #[must_use]
    pub(crate) fn after_new(mut self, positions: &[u64]) -> Self {
        self.depends_on_new = positions.to_vec();

        self
    }

    /// Returns the task forecasting that it needs `level` of input of `kind`,
    /// `what`, `when`.
    #[must_use]
    pub(crate) fn asking(mut self, level: &str, kind: &str, what: &str, when: &str) -> Self {
        self.human_input = json!({ "level": level, "kind": kind, "what": what, "when": when });

        self
    }

    fn value(&self) -> Value {
        json!({
            "title": self.title,
            "brief": "Do it and show the result",
            "acceptance_criteria": ["It works"],
            "kind": self.kind,
            "depends_on": self.depends_on,
            "depends_on_new": self.depends_on_new,
            "human_input": self.human_input,
            "repository": self.repository,
            "links": []
        })
    }
}

/// Returns the final answer that files `tasks` under the open milestone
/// `number`.
pub(crate) fn under(number: u64, tasks: &[Planned], questions: &[&str]) -> ScriptedReply {
    answer(&json!(number), &json!(null), tasks, questions)
}

/// Returns the final answer that creates a milestone, `title` with `goal`,
/// for `tasks`.
pub(crate) fn under_new(
    title: &str,
    goal: &str,
    tasks: &[Planned],
    questions: &[&str],
) -> ScriptedReply {
    answer(
        &json!(null),
        &json!({ "title": title, "goal": goal }),
        tasks,
        questions,
    )
}

fn answer(existing: &Value, new: &Value, tasks: &[Planned], questions: &[&str]) -> ScriptedReply {
    ScriptedReply::answer(
        &json!({
            "existing_milestone": existing,
            "new_milestone_title": new["title"],
            "new_milestone_goal": new["goal"],
            "new_milestone_acceptance_criteria": [],
            "new_milestone_depends_on": [],
            "questions": questions,
            "tasks": tasks.iter().map(Planned::value).collect::<Vec<_>>(),
        }),
        4_000,
        0,
    )
}
