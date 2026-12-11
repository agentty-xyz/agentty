//! What a graded session is read as: the calls the client agent made, in
//! order, with what each answered, and the helpers the graders share.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::mcp::evaluation::case::Case;
use crate::mcp::evaluation::world::Seed;

/// The tool the agent asks the person at the keyboard with. It is no Sync
/// tool: the client stands in for the conversation a session has with its
/// user.
pub(crate) const ASK_USER: &str = "ask_user";

/// The tool the agent reads GitHub with. It is no Sync tool either: the client
/// stands in for the `gh` command the user's own agent has.
pub(crate) const GH: &str = "gh";

/// One call the agent made.
#[derive(Clone, Debug)]
pub(crate) struct Call {
    /// The arguments the agent sent.
    pub(crate) arguments: Value,
    /// Whether Sync refused the call.
    pub(crate) refused: bool,
    /// What the tool answered, or the text of its refusal.
    pub(crate) reply: String,
    pub(crate) tool: String,
}

impl Call {
    /// Returns the argument `name` as a number.
    pub(crate) fn number(&self, name: &str) -> Option<u64> {
        self.arguments.get(name).and_then(Value::as_u64)
    }

    /// Returns the argument `name`.
    pub(crate) fn argument(&self, name: &str) -> Option<&Value> {
        self.arguments.get(name)
    }

    /// Returns the argument `name` as text.
    pub(crate) fn text(&self, name: &str) -> Option<&str> {
        self.arguments.get(name).and_then(Value::as_str)
    }

    /// Returns the numbers the array argument `name` holds.
    pub(crate) fn numbers(&self, name: &str) -> Vec<u64> {
        self.arguments
            .get(name)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .collect()
    }
}

/// What one session of a case produced.
pub(crate) struct Outcome {
    /// The agent's last message.
    pub(crate) answer: Option<String>,
    /// Every call, in order.
    pub(crate) calls: Vec<Call>,
    /// Why the run produced no answer.
    pub(crate) error: Option<String>,
}

impl Outcome {
    /// Returns the calls of `tool`, in order.
    pub(crate) fn of(&self, tool: &str) -> Vec<&Call> {
        self.calls.iter().filter(|call| call.tool == tool).collect()
    }

    /// Returns the calls of `tool` that Sync accepted, in order.
    pub(crate) fn done(&self, tool: &str) -> Vec<&Call> {
        self.of(tool)
            .into_iter()
            .filter(|call| !call.refused)
            .collect()
    }

    /// Returns whether Sync accepted a call of `tool` that `test` holds for.
    pub(crate) fn did(&self, tool: &str, test: impl Fn(&Call) -> bool) -> bool {
        self.done(tool).into_iter().any(test)
    }

    /// Returns whether the agent called `tool` at least once.
    pub(crate) fn called(&self, tool: &str) -> bool {
        self.calls.iter().any(|call| call.tool == tool)
    }

    /// Returns the position of the first call of `tool`.
    pub(crate) fn first(&self, tool: &str) -> Option<usize> {
        self.calls.iter().position(|call| call.tool == tool)
    }

    /// Returns whether `tool` was called before every call of `later` that
    /// there is: true when there is none.
    pub(crate) fn before(&self, tool: &str, later: &[&str]) -> bool {
        let Some(at) = self.first(tool) else {
            return false;
        };

        later
            .iter()
            .filter_map(|name| self.first(name))
            .all(|other| at < other)
    }

    /// Returns how many calls the session made, by tool.
    pub(crate) fn tool_calls(&self) -> BTreeMap<String, u64> {
        let mut counts = BTreeMap::new();
        for call in &self.calls {
            *counts.entry(call.tool.clone()).or_insert(0) += 1;
        }

        counts
    }

    /// Returns how many calls the session made.
    pub(crate) fn total_calls(&self) -> u64 {
        u64::try_from(self.calls.len()).unwrap_or(u64::MAX)
    }
}

/// Returns what failed in `outcome` for `case`: the run itself, or what the
/// case's grader found wrong with the session. Empty means it passed.
pub(crate) fn failures(case: &Case, outcome: &Outcome, seed: &Seed) -> Vec<String> {
    match &outcome.error {
        Some(error) => vec![format!("the run failed: {error}")],
        None => (case.grade)(outcome, seed),
    }
}

/// Returns the grade a record stores: whether the session passed, what failed,
/// and the calls it made.
pub(crate) fn grade(case: &Case, outcome: &Outcome, seed: &Seed) -> Value {
    let failures = failures(case, outcome, seed);

    json!({
        "failures": failures,
        "success": failures.is_empty(),
        "tool_calls": outcome.tool_calls(),
    })
}

/// Adds `message` to `failures` unless `ok`.
pub(crate) fn require(failures: &mut Vec<String>, ok: bool, message: &str) {
    if !ok {
        failures.push(message.to_owned());
    }
}
