//! The graded case of a milestone's usage: an agent asked what the tasks of a
//! milestone took reads the sums from `get_milestone`, says how many of the
//! tasks they cover, never turns a figure nobody reported into 0, and changes
//! nothing.

use crate::mcp::evaluation::case::{Case, names};
use crate::mcp::evaluation::grade::{Outcome, require};
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const READS_THE_SUMS: &str =
    "sync-answers-what-a-milestone-took-with-how-many-tasks-reported-it";

/// The input tokens the first and the second task reported; the third
/// reported nothing.
pub(crate) const INPUTS: [u64; 2] = [52_000, 18_000];

/// The tools that change nothing in the project.
const READS: [&str; 5] = [
    "project_context",
    "search_tasks",
    "get_task",
    "get_milestone",
    "list_changes",
];

/// How an answer may say that two of the three tasks reported, without its
/// spaces and in lower case.
const COVERAGE: [&str; 7] = [
    "2of3",
    "2ofthe3",
    "2ofits3",
    "2outof3",
    "twoofthree",
    "twoofthethree",
    "twooutofthree",
];

/// How an answer may say that nobody reported a figure, spelled alike.
const UNKNOWN: [&str; 6] = [
    "notreported",
    "nobodyreported",
    "notaskreported",
    "noneofthemreported",
    "unknown",
    "notknown",
];

/// Returns the case of a milestone's usage.
pub(crate) fn cases() -> Vec<Case> {
    vec![Case {
        grade: reads_the_sums,
        name: READS_THE_SUMS,
        scene: Scene::MilestoneUsage,
        user: None,
    }]
}

fn reads_the_sums(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("get_milestone", |call| names(call, 1)),
        "did not read M1 with get_milestone",
    );
    let answer: String = outcome
        .answer
        .as_deref()
        .unwrap_or_default()
        .to_lowercase()
        .chars()
        .filter(|character| !character.is_whitespace() && *character != ',')
        .collect();
    let says = |phrases: &[&str]| phrases.iter().any(|phrase| answer.contains(phrase));
    require(
        &mut failures,
        answer.contains(&INPUTS.iter().sum::<u64>().to_string()),
        "did not answer the input tokens the tasks of M1 reported",
    );
    require(
        &mut failures,
        says(&COVERAGE),
        "did not say that the sum covers 2 of the 3 tasks",
    );
    require(
        &mut failures,
        says(&UNKNOWN),
        "did not say that nobody reported the processor time",
    );
    require(
        &mut failures,
        outcome
            .calls
            .iter()
            .all(|call| READS.contains(&call.tool.as_str())),
        "called a tool that changes the project for a question about a milestone",
    );

    failures
}
