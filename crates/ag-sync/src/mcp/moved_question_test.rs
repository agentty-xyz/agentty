//! What the reply of `edit_task` says of a standing decision's answer when the
//! edit moves the question to another topic.

use serde_json::{Value, json};

use super::{Fixture, TestResult};
use crate::body::SetStandingDecision;
use crate::service::test_support::actor;

/// The line that says the answer of the decision on `merge` is gone.
const WITHDRAWN: &str =
    "The answer of the standing decision on merge was withdrawn: the forecast left its topic.";

/// Returns a likely approval at landing, of `topic` when it is given.
fn approval(topic: Option<&str>) -> Value {
    let mut forecast = json!({
        "level": "likely", "kind": "approval", "when": "at_landing", "what": "approve it"
    });
    if let Some(topic) = topic {
        forecast["topic"] = json!(topic);
    }

    forecast
}

/// Returns a project that keeps a decision of `merge` and one of `takeover`,
/// and whose task 1 the first answers.
async fn answered_by_merge() -> TestResult<Fixture> {
    let fixture = Fixture::new().await?;
    for (topic, text) in [("merge", "Merge it"), ("takeover", "Take it")] {
        fixture
            .service
            .set_decision(
                fixture.octocat.keyed(),
                topic,
                &SetStandingDecision {
                    actor: actor(),
                    text: text.to_owned(),
                },
            )
            .await
            .map_err(|error| format!("{error:?}"))?;
    }
    fixture
        .ok(
            "create_task",
            json!({
                "title": "Land it", "brief": "", "milestone": 1, "claim": false,
                "acceptance_criteria": ["It works"], "human_input": approval(Some("merge"))
            }),
        )
        .await?;

    Ok(fixture)
}

/// Returns the reply to the edit that gives task 1 the forecast `forecast`.
async fn edit(fixture: &Fixture, forecast: Value) -> TestResult<String> {
    fixture
        .ok("edit_task", json!({ "number": 1, "human_input": forecast }))
        .await
}

#[tokio::test]
async fn an_edit_says_that_a_decisions_answer_is_gone_and_the_question_waits() -> TestResult {
    // Arrange
    let mut replies = Vec::new();

    // Act
    for forecast in [
        approval(Some("spending")),
        approval(None),
        json!({ "level": "none" }),
    ] {
        replies.push(edit(&answered_by_merge().await?, forecast).await?);
    }

    // Assert
    let waits = format!("{WITHDRAWN} The question waits on a person's answer.");
    assert!(replies[0].ends_with(&waits), "{replies:?}");
    assert!(
        replies[1].ends_with(&format!(
            "{WITHDRAWN} The question is open: where project_context says agents decide, the \
             agent that holds the task settles it with record_decision; elsewhere a person \
             answers it."
        )),
        "an agent may decide it: {replies:?}"
    );
    assert!(replies[2].ends_with(WITHDRAWN), "no question: {replies:?}");

    Ok(())
}

#[tokio::test]
async fn an_edit_shows_the_answer_a_decision_gives_the_question_asked_now() -> TestResult {
    // Arrange
    let fixture = answered_by_merge().await?;

    // Act
    let moved = edit(&fixture, approval(Some("takeover"))).await?;
    let mut required = approval(Some("takeover"));
    required["level"] = json!("required");
    let kept = edit(&fixture, required).await?;
    let titled = fixture
        .ok("edit_task", json!({ "number": 1, "title": "Take it over" }))
        .await?;

    // Assert
    let answer = "Answered by the standing decision on takeover, set by admin at";
    assert!(
        moved.contains(&format!("\n{WITHDRAWN}\n{answer}")) && moved.contains("Take it"),
        "{moved}"
    );
    assert!(
        kept.contains(answer) && !kept.contains("withdrawn"),
        "{kept}"
    );
    assert_eq!(titled, "#1 is titled: Take it over.");

    Ok(())
}
