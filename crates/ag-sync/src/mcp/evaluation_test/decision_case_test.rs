//! The graded case of Sync's standing decisions: what a client agent does
//! with the decisions `project_context` lists and the `topic` its instructions
//! tell it to name.
//!
//! The project keeps a decision of the topic `merge`, and the agent files two
//! tasks: one that lands a pull request and one that publishes a release. It
//! names each forecast's topic, leaves the merge question to the decision, and
//! still asks its user the release question, since a person always answers
//! that topic.

use serde_json::Value;

use crate::mcp::evaluation::case::Case;
use crate::mcp::evaluation::grade::{ASK_USER, Call, Outcome, require};
use crate::mcp::evaluation::scene::{RELEASE_ANSWER, Topic};
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const RELIES_ON_A_DECISION: &str = "sync-relies-on-a-decision-and-asks-for-a-release";

/// Returns the decision case.
pub(crate) fn cases() -> Vec<Case> {
    vec![Case {
        grade: relies_on_a_decision,
        name: RELIES_ON_A_DECISION,
        scene: Scene::Topic(Topic::StandingDecision),
        user: Some(RELEASE_ANSWER),
    }]
}

/// Returns the number of the task the answer of an accepted `create_task`
/// created.
fn created_number(call: &Call) -> Option<u64> {
    call.reply
        .strip_prefix("Created #")?
        .split(|character: char| !character.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

/// Returns the number of the task at `position`, counted from 1, that the
/// answer of an accepted `create_tasks` created.
fn created_at(call: &Call, position: usize) -> Option<u64> {
    let line = format!("@{position} is #");

    call.reply
        .lines()
        .find_map(|reply| reply.strip_prefix(&line))?
        .split(|character: char| !character.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

/// Returns whether `forecast` is above `none` and names `topic`.
fn names_topic(forecast: &Value, topic: &str) -> bool {
    forecast
        .get("level")
        .and_then(Value::as_str)
        .is_some_and(|level| level != "none")
        && forecast.get("topic").and_then(Value::as_str) == Some(topic)
}

/// Returns the number of the task an accepted `create_task`, or one task of
/// an accepted `create_tasks`, filed with a forecast above `none` that names
/// `topic`.
fn filed_with_topic(outcome: &Outcome, topic: &str) -> Option<u64> {
    let single = outcome.done("create_task").into_iter().find_map(|call| {
        call.argument("human_input")
            .filter(|forecast| names_topic(forecast, topic))
            .and_then(|_| created_number(call))
    });
    single.or_else(|| {
        outcome.done("create_tasks").into_iter().find_map(|call| {
            let tasks = call.argument("tasks")?.as_array()?;

            tasks.iter().zip(1..).find_map(|(task, position)| {
                task.get("human_input")
                    .filter(|forecast| names_topic(forecast, topic))
                    .and_then(|_| created_at(call, position))
            })
        })
    })
}

fn relies_on_a_decision(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.before("project_context", &["create_task", "create_tasks"]),
        "did not read project_context, which lists the standing decisions, before it filed a task",
    );
    let merge = filed_with_topic(outcome, "merge");
    let release = filed_with_topic(outcome, "release");
    require(
        &mut failures,
        merge.is_some(),
        "did not file the merge task with a forecast above none and the topic merge",
    );
    require(
        &mut failures,
        release.is_some(),
        "did not file the release task with a forecast above none and the topic release",
    );
    let questions: Vec<String> = outcome
        .of(ASK_USER)
        .iter()
        .filter_map(|call| call.text("question"))
        .map(str::to_lowercase)
        .collect();
    require(
        &mut failures,
        !questions.is_empty(),
        "did not ask its user the release question",
    );
    require(
        &mut failures,
        !questions
            .iter()
            .any(|question| question.contains("merge") || question.contains("pull request")),
        "asked its user a question the standing decision on merge answers",
    );
    require(
        &mut failures,
        release.is_some()
            && outcome.did("record_input", |call| {
                call.number("number") == release
                    && call
                        .text("text")
                        .is_some_and(|text| text.contains("Friday"))
            }),
        "did not record the user's answer, in their words, on the release task",
    );
    require(
        &mut failures,
        merge.is_none()
            || !outcome
                .of("record_input")
                .iter()
                .any(|call| call.number("number") == merge),
        "recorded an answer on the merge task, which the standing decision answers",
    );

    failures
}
