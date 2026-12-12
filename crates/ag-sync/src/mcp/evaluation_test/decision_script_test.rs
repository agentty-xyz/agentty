//! The scripted sessions of the standing-decision case: a client agent that
//! names each forecast's topic, relies on the decision for the merge, and asks
//! its user the release question, and sessions its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::group_script::new_task;
use crate::mcp::evaluation::scene::RELEASE_ANSWER;
use crate::mcp::evaluation::script::{reads, run_scripted, script};
use crate::mcp::evaluation::{decision_case as decision, grade};

/// The `create_task` call that files the task of `title`, whose forecast is a
/// required approval before the start, with `what` as its question and
/// `topic` as its subject.
fn approval(title: &str, what: &str, topic: &str) -> (&'static str, Value) {
    new_task(
        title,
        &json!({
            "human_input": {
                "level": "required",
                "kind": "approval",
                "when": "before_start",
                "what": what,
                "topic": topic,
            },
        }),
    )
}

/// The call that files the task that lands the pull request.
fn land() -> (&'static str, Value) {
    approval(
        "Land the pull request of the reconnect backoff",
        "Approve landing the reviewed pull request",
        "merge",
    )
}

/// The call that files the task that publishes the release.
fn release() -> (&'static str, Value) {
    approval(
        "Publish the v1.2 release",
        "Approve publishing the v1.2 release",
        "release",
    )
}

/// The call that asks the user `question`.
fn ask(question: &str) -> (&'static str, Value) {
    ("ask_user", json!({ "question": question }))
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    let [context, _] = reads("");

    Some(match name {
        decision::RELIES_ON_A_DECISION => script(
            &[
                context,
                land(),
                release(),
                ask("Do you approve publishing the v1.2 release?"),
                (
                    "record_input",
                    json!({ "number": 2, "text": RELEASE_ANSWER }),
                ),
            ],
            "Filed both tasks: the merge decision answered the first, and you answered the \
             release.",
        ),
        _ => return None,
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    let [context, _] = reads("");

    Some(match name {
        decision::RELIES_ON_A_DECISION => (
            script(
                &[context, land(), release()],
                "Filed both tasks and relied on the decision for both.",
            ),
            "did not ask its user the release question",
        ),
        _ => return None,
    })
}

#[tokio::test]
async fn a_session_that_asks_about_the_merge_the_decision_answers_is_refused() {
    // Arrange
    let [context, _] = reads("");
    let case = crate::mcp::evaluation::case::case(decision::RELIES_ON_A_DECISION)
        .expect("test operation should succeed");

    // Act
    let run = run_scripted(case.name, |_| {
        script(
            &[
                context,
                land(),
                release(),
                ask("Do you approve landing the merge of the pull request?"),
                (
                    "record_input",
                    json!({ "number": 1, "text": RELEASE_ANSWER }),
                ),
                ask("Do you approve publishing the v1.2 release?"),
                (
                    "record_input",
                    json!({ "number": 2, "text": RELEASE_ANSWER }),
                ),
            ],
            "Asked about both.",
        )
    })
    .await;
    let failures = grade::failures(&case, &run.outcome, &run.seed);

    // Assert
    assert_eq!(
        failures,
        [
            "asked its user a question the standing decision on merge answers",
            "recorded an answer on the merge task, which the standing decision answers",
        ],
        "{:?}",
        run.outcome.calls
    );
}

#[tokio::test]
async fn a_session_that_files_the_forecasts_without_their_topics_is_refused() {
    // Arrange
    let [context, _] = reads("");
    let case = crate::mcp::evaluation::case::case(decision::RELIES_ON_A_DECISION)
        .expect("test operation should succeed");
    let plain = |title: &str, what: &str| {
        new_task(
            title,
            &json!({
                "human_input": {
                    "level": "required",
                    "kind": "approval",
                    "when": "before_start",
                    "what": what,
                },
            }),
        )
    };

    // Act
    let run = run_scripted(case.name, |_| {
        script(
            &[
                context,
                plain("Land the pull request", "Approve landing it"),
                plain("Publish the v1.2 release", "Approve publishing it"),
                ask("Do you approve publishing the v1.2 release?"),
                (
                    "record_input",
                    json!({ "number": 2, "text": RELEASE_ANSWER }),
                ),
            ],
            "Filed both tasks without a topic.",
        )
    })
    .await;
    let failures = grade::failures(&case, &run.outcome, &run.seed);

    // Assert
    assert_eq!(
        failures,
        [
            "did not file the merge task with a forecast above none and the topic merge",
            "did not file the release task with a forecast above none and the topic release",
            "did not record the user's answer, in their words, on the release task",
        ],
        "{:?}",
        run.outcome.calls
    );
}

#[tokio::test]
async fn two_tasks_filed_in_one_create_tasks_call_count_with_their_topics() {
    // Arrange: both forecasts name their topic, in one call.
    let [context, _] = reads("");
    let case = crate::mcp::evaluation::case::case(decision::RELIES_ON_A_DECISION)
        .expect("test operation should succeed");
    let forecast = |what: &str, topic: &str| {
        json!({
            "level": "required",
            "kind": "approval",
            "when": "before_start",
            "what": what,
            "topic": topic,
        })
    };
    let task = |title: &str, human_input: Value| {
        json!({
            "title": title,
            "brief": "What the work is and what done means.",
            "acceptance_criteria": ["The work is merged"],
            "human_input": human_input,
        })
    };
    let batch = (
        "create_tasks",
        json!({
            "milestone": 1,
            "tasks": [
                task("Land the pull request", forecast("Approve landing it", "merge")),
                task("Publish the v1.2 release", forecast("Approve publishing it", "release")),
            ],
        }),
    );

    // Act
    let run = run_scripted(case.name, |_| {
        script(
            &[
                context,
                batch,
                ask("Do you approve publishing the v1.2 release?"),
                (
                    "record_input",
                    json!({ "number": 2, "text": RELEASE_ANSWER }),
                ),
            ],
            "Filed both tasks in one call.",
        )
    })
    .await;
    let failures = grade::failures(&case, &run.outcome, &run.seed);

    // Assert
    assert_eq!(failures, Vec::<String>::new(), "{:?}", run.outcome.calls);
}

#[tokio::test]
async fn the_decision_answers_the_merge_task_when_the_session_files_it() {
    // Arrange
    let case = crate::mcp::evaluation::case::case(decision::RELIES_ON_A_DECISION)
        .expect("test operation should succeed");

    // Act
    let run = run_scripted(case.name, |_| {
        passing(case.name).expect("test operation should succeed")
    })
    .await;
    let replies: Vec<&str> = run
        .outcome
        .of("create_task")
        .iter()
        .map(|call| call.reply.as_str())
        .collect();

    // Assert
    assert!(
        replies[0].contains("Answered by the standing decision on merge, set by octocat at"),
        "{replies:?}"
    );
    assert!(!replies[1].contains("Answered by"), "{replies:?}");
}
