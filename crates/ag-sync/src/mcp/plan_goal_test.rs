//! The `plan_goal` tool called as an agent calls it: the text of the prompt of
//! the same name, no change to the project, and when its description says to
//! call it.

use rmcp::model::JsonObject;
use serde_json::{Value, json};

use super::super::{McpCaller, SyncMcp, prompt, tool};
use super::{TestResult, answer};
use crate::service::test_support::{Harness, PROJECT_KEY, octocat};

/// Returns the arguments `value` as a call or a prompt request carries them.
fn arguments(value: &Value) -> JsonObject {
    value.as_object().cloned().unwrap_or_default()
}

/// Returns the owner of the project of `harness` as a caller on its address.
fn owner(harness: &Harness) -> McpCaller {
    McpCaller {
        account: octocat(),
        project: Some(harness.project.clone()),
        project_scope: None,
    }
}

/// Returns the text of the planning prompt for `goal`.
fn prompt_text(goal: &str) -> TestResult<String> {
    let rendered = prompt::get(
        prompt::PLAN_GOAL,
        Some(&arguments(&json!({ "goal": goal }))),
        Some(PROJECT_KEY),
        true,
    )?;

    rendered
        .messages
        .iter()
        .find_map(|message| message.content.as_text().map(|text| text.text.clone()))
        .ok_or_else(|| "the prompt has no text".into())
}

#[tokio::test]
async fn the_tool_answers_the_text_of_the_prompt_and_changes_nothing() -> TestResult {
    // Arrange
    let harness = Harness::new().await.map_err(|error| format!("{error:?}"))?;
    let caller = owner(&harness);
    let keyless = McpCaller {
        project: None,
        ..caller.clone()
    };
    let server = SyncMcp::new(harness.service.clone(), true);
    let goal = "  Export invoices as CSV\nfrom the billing page ";
    let expected = prompt_text(goal)?;
    let before = answer(&server.call(&caller, "list_changes", None).await?);

    // Act
    let on_its_project = server
        .call(
            &caller,
            "plan_goal",
            Some(arguments(&json!({ "goal": goal }))),
        )
        .await?;
    let named = server
        .call(
            &keyless,
            "plan_goal",
            Some(arguments(&json!({ "goal": goal, "project": PROJECT_KEY }))),
        )
        .await?;

    // Assert
    assert!(expected.contains("Goal: Export invoices as CSV\nfrom the billing page\n"));
    assert_eq!(answer(&on_its_project), (false, expected.clone()));
    assert_eq!(
        answer(&named),
        (false, format!("In project {PROJECT_KEY}:\n{expected}"))
    );
    assert_eq!(
        answer(&server.call(&caller, "list_changes", None).await?),
        before
    );

    Ok(())
}

#[tokio::test]
async fn a_goal_that_is_blank_too_long_or_missing_is_refused() -> TestResult {
    // Arrange
    let harness = Harness::new().await.map_err(|error| format!("{error:?}"))?;
    let caller = owner(&harness);
    let server = SyncMcp::new(harness.service.clone(), true);
    let limit = "goal must be 1 to 2000 characters. Fix it and call the tool again.";

    // Act
    let mut answers = Vec::new();
    for value in [
        json!({ "goal": " \n " }),
        json!({ "goal": "é".repeat(2_001) }),
        json!({ "goal": "é".repeat(2_000) }),
        json!({}),
    ] {
        let result = server
            .call(&caller, "plan_goal", Some(arguments(&value)))
            .await?;
        answers.push(answer(&result));
    }

    // Assert
    assert_eq!(answers[0], (true, limit.to_owned()));
    assert_eq!(answers[1], (true, limit.to_owned()));
    assert!(!answers[2].0, "{}", answers[2].1);
    assert!(
        answers[3].0 && answers[3].1.contains("missing field `goal`"),
        "{}",
        answers[3].1
    );

    Ok(())
}

#[test]
fn the_description_says_when_to_call_the_tool_and_when_to_skip_it() {
    // Arrange
    let tools = tool::tools();

    // Act
    let description = tools
        .iter()
        .find(|tool| tool.name == "plan_goal")
        .and_then(|tool| tool.description.as_deref())
        .unwrap_or_default();

    // Assert
    for rule in [
        "Call it when your user wants something that is not planned work yet, however they word \
         it, and before you file a milestone with several tasks",
        "when a prompt your user started, such as plan_goal or import_issues, gave you the steps \
         already",
    ] {
        assert!(description.contains(rule), "{description}");
    }
}

#[test]
fn filing_a_milestone_points_to_the_planning_steps() {
    // Arrange
    let tools = tool::tools();

    // Act
    let description = tools
        .iter()
        .find(|tool| tool.name == "create_milestone")
        .and_then(|tool| tool.description.as_deref())
        .unwrap_or_default();

    // Assert
    assert!(
        description.contains("Call plan_goal before you file one with several tasks."),
        "{description}"
    );
}
