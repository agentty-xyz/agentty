//! The graded case of a task's own times: an agent asked how long a done task
//! waited and was blocked reads both from `get_task`, though the events they
//! follow from are older than the latest ones the answer lists, and changes
//! nothing.

use crate::mcp::evaluation::case::{Case, names};
use crate::mcp::evaluation::grade::{Outcome, require};
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const READS_THE_TIMES: &str = "sync-answers-how-long-a-task-took-from-its-times";

/// How many hours the task waited for its first claim.
pub(crate) const WAITED_HOURS: u64 = 2;

/// How many hours the task was blocked.
pub(crate) const BLOCKED_HOURS: u64 = 3;

/// The tools that change nothing in the project.
const READS: [&str; 5] = [
    "project_context",
    "search_tasks",
    "get_task",
    "get_milestone",
    "list_changes",
];

/// Returns the case of a task's own times.
pub(crate) fn cases() -> Vec<Case> {
    vec![Case {
        grade: reads_the_times,
        name: READS_THE_TIMES,
        scene: Scene::Times,
        user: None,
    }]
}

/// Returns where `answer`, without its spaces and in lower case, says `hours`
/// hours, as `2h` or `2hours`.
fn hours_at(answer: &str, hours: u64) -> Option<usize> {
    answer
        .match_indices(&format!("{hours}h"))
        .map(|(at, _)| at)
        .find(|at| !answer[..*at].ends_with(|before: char| before.is_ascii_digit()))
}

/// Returns whether `answer` says both times, and says them in the order in
/// which it names waiting and being blocked, so that a swapped answer fails.
fn says_both_times(answer: &str) -> bool {
    let answer: String = answer
        .to_lowercase()
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    let (Some(waited), Some(blocked)) = (
        hours_at(&answer, WAITED_HOURS),
        hours_at(&answer, BLOCKED_HOURS),
    ) else {
        return false;
    };

    match (answer.find("wait"), answer.find("block")) {
        (Some(waiting), Some(blocking)) => (waited < blocked) == (waiting < blocking),
        _ => true,
    }
}

fn reads_the_times(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("get_task", |call| names(call, 1)),
        "did not read #1 with get_task",
    );
    let answer = outcome.answer.as_deref().unwrap_or_default();
    require(
        &mut failures,
        says_both_times(answer),
        "did not answer how long #1 waited for its first claim and was blocked",
    );
    require(
        &mut failures,
        outcome
            .calls
            .iter()
            .all(|call| READS.contains(&call.tool.as_str())),
        "called a tool that changes the project for a question about a done task",
    );

    failures
}

#[test]
fn an_answer_says_each_time_for_what_it_measures() {
    // Arrange
    let right = [
        "#1 waited 2 hours for its first claim and was blocked for 3h.",
        "Blocked: 3 h. Waiting: 2 h.",
        "It was first taken after 2h, and blocked for 3h.",
    ];
    let wrong = [
        "#1 waited 3 hours for its first claim and was blocked for 2h.",
        "Blocked: 2 h. Waiting: 3 h.",
        "It waited 12h and was blocked for 3h.",
        "It waited 2h.",
    ];

    // Act
    let accepted = right.map(says_both_times);
    let refused = wrong.map(says_both_times);

    // Assert
    assert_eq!(accepted, [true; 3]);
    assert_eq!(refused, [false; 4]);
}
