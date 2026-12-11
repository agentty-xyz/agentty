//! The planner's answer: its schema, and the proposal an answer states.

use ag_sync_types::human_input::{Kind, Level, When};
use ag_sync_types::model::TaskKind;
use ag_sync_types::proposal::ProposedMilestone;
use serde_json::{Value, json};

use super::{proposal_from_answer, proposal_schema_value};

/// A valid answer that files one checkpoint under the existing milestone 1.
fn answer() -> Value {
    json!({
        "existing_milestone": 1,
        "new_milestone_title": null,
        "new_milestone_goal": null,
        "new_milestone_acceptance_criteria": [],
        "new_milestone_depends_on": [],
        "questions": ["Which repository?"],
        "tasks": [{
            "title": "Add search",
            "brief": "Search the board",
            "acceptance_criteria": ["Search works"],
            "kind": "checkpoint",
            "depends_on": [2],
            "depends_on_new": [],
            "human_input": {
                "level": "likely",
                "kind": "decision",
                "what": "Pick the scope",
                "when": "before_start"
            },
            "repository": null,
            "links": [{ "label": null, "target": "https://example.com/issue/1" }]
        }]
    })
}

#[test]
fn an_answer_states_a_proposal_with_forecasts_and_links() {
    // Act
    let proposal = proposal_from_answer(answer());

    // Assert
    let proposal = proposal.expect("a valid proposal");
    assert_eq!(proposal.milestone, ProposedMilestone::Existing(1));
    assert_eq!(proposal.questions, ["Which repository?"]);
    let task = &proposal.tasks[0];
    assert_eq!(task.kind, TaskKind::Checkpoint);
    assert_eq!(task.depends_on, [2]);
    assert_eq!(task.links[0].target, "https://example.com/issue/1");
    let forecast = task.human_input.as_ref().expect("a forecast");
    assert_eq!(forecast.level, Level::Likely);
    assert_eq!(forecast.kind, Some(Kind::Decision));
    assert_eq!(forecast.what.as_deref(), Some("Pick the scope"));
    assert_eq!(forecast.when, Some(When::BeforeStart));
}

#[test]
fn an_answer_may_name_a_new_milestone() -> Result<(), String> {
    // Arrange
    let mut named = answer();
    named["existing_milestone"] = Value::Null;
    named["new_milestone_title"] = json!("Search");
    named["new_milestone_goal"] = json!("Find work by meaning");
    named["new_milestone_acceptance_criteria"] = json!(["Search ships"]);
    named["new_milestone_depends_on"] = json!([1]);

    // Act
    let proposal = proposal_from_answer(named).expect("a valid proposal");

    // Assert
    let ProposedMilestone::New(milestone) = proposal.milestone else {
        return Err("a new milestone".to_owned());
    };
    assert_eq!(milestone.title, "Search");
    assert_eq!(milestone.goal, "Find work by meaning");
    assert_eq!(milestone.acceptance_criteria, ["Search ships"]);
    assert_eq!(milestone.depends_on, [1]);

    Ok(())
}

#[test]
fn an_answer_without_a_goal_for_its_new_milestone_gets_an_empty_one() -> Result<(), String> {
    // Arrange
    let mut named = answer();
    named["existing_milestone"] = Value::Null;
    named["new_milestone_title"] = json!("Search");

    // Act
    let proposal = proposal_from_answer(named).expect("a valid proposal");

    // Assert
    let ProposedMilestone::New(milestone) = proposal.milestone else {
        return Err("a new milestone".to_owned());
    };
    assert_eq!(milestone.goal, "");

    Ok(())
}

#[test]
fn an_answer_naming_both_or_neither_milestone_is_retryable() {
    // Arrange
    let mut both = answer();
    both["new_milestone_title"] = json!("Search");
    let mut neither = answer();
    neither["existing_milestone"] = Value::Null;

    for answer in [both, neither] {
        // Act
        let failure = proposal_from_answer(answer).expect_err("a failure");

        // Assert
        assert!(failure.retryable);
        assert_eq!(
            failure.reason,
            "The planner named both or neither of an existing and a new milestone"
        );
    }
}

#[test]
fn an_answer_that_does_not_match_the_schema_is_retryable_and_says_nothing_of_it() {
    // Arrange
    let mut extra = answer();
    extra["secret"] = json!("sk-never-echoed");

    for answer in [extra, json!({ "tasks": "none" }), json!(null)] {
        // Act
        let failure = proposal_from_answer(answer).expect_err("a failure");

        // Assert
        assert!(failure.retryable);
        assert_eq!(
            failure.reason,
            "The planner's answer did not match the schema"
        );
    }
}

#[test]
fn the_schema_requires_every_property_and_allows_no_other() {
    // Act
    let schema = proposal_schema_value();

    // Assert
    assert_eq!(schema["additionalProperties"], json!(false));
    assert_eq!(schema["required"].as_array().map(Vec::len), Some(7));
    let task = &schema["properties"]["tasks"]["items"];
    assert_eq!(task["additionalProperties"], json!(false));
    assert_eq!(task["required"].as_array().map(Vec::len), Some(9));
    assert_eq!(
        task["properties"]["kind"]["enum"],
        json!(["task", "checkpoint"])
    );
}
