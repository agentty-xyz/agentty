//! The warning about a step that only a person takes after a change lands: the
//! tools that give it, what it names, and what it leaves alone.

use serde_json::{Value, json};

use super::{Fixture, TestResult};

/// Returns a task titled `title` with the criteria `criteria` and the forecast
/// `forecast`.
fn task(title: &str, criteria: &[&str], forecast: &Value) -> Value {
    json!({
        "acceptance_criteria": criteria,
        "brief": "Goal",
        "human_input": forecast,
        "title": title,
    })
}

/// Returns the arguments of `create_task` for `task`.
fn alone(mut task: Value) -> Value {
    task["milestone"] = json!(1);
    task["claim"] = json!(false);

    task
}

/// Returns a certain forecast of a manual action due `when`.
fn manual_action(when: &str) -> Value {
    json!({ "level": "certain", "kind": "manual_action", "when": when, "what": "Run the copy job" })
}

/// Returns the start of the warning on task `number`, which `holds` a step.
fn warning(number: u64, holds: &str) -> String {
    format!(
        "Warning: #{number} may not be finishable by its own change: {holds}. Nothing was refused."
    )
}

const NAMES_ONE: &str = "criterion 2 names an act that a person performs";
const LATE: &str = "its human_input forecast is a manual_action due after the work starts";

#[tokio::test]
async fn a_persons_step_warns_when_filing_and_the_task_is_filed() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let none = json!({ "level": "none" });
    let step = ["Tests pass", "The owner runs the copy job"];

    // Act
    let named = fixture
        .ok("create_task", alone(task("Copy sessions", &step, &none)))
        .await?;
    let late = fixture
        .ok(
            "create_task",
            alone(task(
                "Rotate signing keys",
                &["Tests pass"],
                &manual_action("at_landing"),
            )),
        )
        .await?;
    let plan = fixture
        .ok(
            "create_tasks",
            json!({ "milestone": 1, "tasks": [
                task("Archive stale invoices", &step, &manual_action("mid_work")),
                task("Render the weekly report", &["The page loads after the deploy"], &none),
                task("Run the mailbox import", &step, &manual_action("before_start")),
            ] }),
        )
        .await?;
    let read = fixture.ok("get_task", json!({ "number": 1 })).await?;

    // Assert
    assert!(named.contains(&warning(1, NAMES_ONE)), "{named}");
    assert!(
        named.contains(
            "split it off: call edit_task so that the criteria and forecast of #1 hold what its \
             change can prove, leaving a required forecast to your user's answer, and create_task \
             for the person's step, with depends_on [1] and a human_input forecast of kind \
             manual_action, when before_start."
        ),
        "{named}"
    );
    assert!(late.contains(&warning(2, LATE)), "{late}");
    assert!(
        plan.contains(&format!(
            "\n    {}",
            warning(3, &format!("{NAMES_ONE}, and {LATE}"))
        )),
        "{plan}"
    );
    assert_eq!(plan.matches("Warning").count(), 1, "{plan}");
    assert!(read.contains("The owner runs the copy job"), "{read}");

    Ok(())
}

#[tokio::test]
async fn an_edit_warns_about_a_persons_step_only_when_it_sets_criteria_or_a_forecast() -> TestResult
{
    // Arrange
    let fixture = Fixture::new().await?;
    let none = json!({ "level": "none" });
    fixture
        .ok(
            "create_task",
            alone(task("Copy sessions", &["Tests pass"], &none)),
        )
        .await?;
    let edit = async |field: &str, value: Value| {
        let mut arguments = json!({ "number": 1 });
        arguments[field] = value;

        fixture.ok("edit_task", arguments).await
    };

    // Act
    let criteria = edit(
        "acceptance_criteria",
        json!([
            "The owner confirms the plan and the owner runs the copy job",
            "The stack is applied by a maintainer",
            "The owner approves the wording",
        ]),
    )
    .await?;
    let retitled = edit("title", json!("Copy the old sessions")).await?;
    let late = edit("human_input", manual_action("at_landing")).await?;
    let own_step = edit("human_input", manual_action("before_start")).await?;

    // Assert
    assert!(
        criteria.contains(&warning(
            1,
            "criteria 1 and 2 name an act that a person performs"
        )),
        "{criteria}"
    );
    assert!(
        criteria.contains("Warning: criterion 3 names a person's confirmation or approval"),
        "a criterion that both warnings fit is only a step: {criteria}"
    );
    assert!(!retitled.contains("Warning"), "{retitled}");
    assert!(
        late.contains(&warning(
            1,
            &format!("criteria 1 and 2 name an act that a person performs, and {LATE}")
        )),
        "{late}"
    );
    assert!(!own_step.contains("Warning"), "{own_step}");

    Ok(())
}
