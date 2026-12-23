//! The reminder of the started milestones that are still open, in the
//! answers that start one more.

use serde_json::{Value, json};

use super::{Fixture, TestResult};

/// The last lines of every reminder.
const REMINDER: &str = "This is a reminder, not an order: keep any task you hold. The project's \
                        milestone order decides what comes next, and \"Ready to take\" follows \
                        it. Use move_milestone only for an order the owner states.";

/// Returns the arguments of a task `title` under `milestone`, claimed at once
/// when `claim` says so.
fn task(title: &str, milestone: u64, claim: bool) -> Value {
    json!({
        "acceptance_criteria": ["It works"],
        "brief": "Goal",
        "claim": claim,
        "human_input": { "level": "none" },
        "milestone": milestone,
        "title": title,
    })
}

impl Fixture {
    /// Creates the milestone `title` and returns the answer.
    async fn milestone(&self, title: &str) -> TestResult<String> {
        self.ok(
            "create_milestone",
            json!({ "title": title, "goal": "A goal" }),
        )
        .await
    }

    /// Files two tasks, `first` and `second`, under `milestone`, and claims
    /// `first`.
    async fn start(&self, milestone: u64, first: &str, second: &str) -> TestResult {
        self.ok("create_task", task(second, milestone, false))
            .await?;
        self.ok("create_task", task(first, milestone, true)).await?;

        Ok(())
    }
}

#[tokio::test]
async fn answers_that_start_a_milestone_name_the_started_ones_still_open() -> TestResult {
    // Arrange: M1 is started, with #1 to take.
    let fixture = Fixture::new().await?;
    fixture
        .start(1, "Cache the oven state", "Tune the colors")
        .await?;
    let expected = format!(
        "\nOther milestones that are started and unfinished:\n    M1 Oven and diffs: 2 open \
         tasks, 1 can start now, started 2026-11-24\n{REMINDER}"
    );

    // Act
    let created = fixture.milestone("Sidebar").await?;
    fixture
        .ok("create_task", task("Draw the sidebar", 2, false))
        .await?;
    let claimed = fixture.ok("claim_task", json!({ "number": 3 })).await?;
    let later = fixture
        .ok("create_task", task("Name the sidebar", 2, true))
        .await?;
    fixture.milestone("Export").await?;
    let filed = fixture
        .ok("create_task", task("Write the export", 3, true))
        .await?;

    // Assert
    for answer in [&created, &filed] {
        assert!(answer.ends_with(&expected), "{answer}");
    }
    assert!(
        claimed.contains(&format!("{expected}\n\nYour account also holds (1):\n#2 ")),
        "{claimed}"
    );
    assert!(claimed.contains("\nclaim_id: clm_"), "{claimed}");
    assert!(!later.contains("started and unfinished"), "{later}");

    Ok(())
}

#[tokio::test]
async fn a_project_with_nothing_else_started_gets_no_reminder() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;

    // Act
    let created = fixture.milestone("Sidebar").await?;
    let claimed = fixture
        .ok("create_task", task("Draw the sidebar", 2, true))
        .await?;

    // Assert
    for answer in [&created, &claimed] {
        assert!(!answer.contains("started and unfinished"), "{answer}");
    }

    Ok(())
}

#[tokio::test]
async fn any_number_of_started_milestones_is_allowed_and_the_reminder_counts_the_rest() -> TestResult
{
    // Arrange: four milestones are started, each with one task to take.
    let fixture = Fixture::new().await?;
    for (milestone, first, second) in [
        (1, "Cache the oven state", "Tune the colors"),
        (2, "Draw the sidebar", "Rename the settings"),
        (3, "Write the export", "Compress old logs"),
        (4, "Paginate search results", "Validate uploaded images"),
    ] {
        if milestone > 1 {
            fixture.milestone(&format!("Goal {milestone}")).await?;
        }
        fixture.start(milestone, first, second).await?;
    }

    // Act
    let created = fixture.milestone("Goal 5").await?;

    // Assert
    for line in ["M1 Oven and diffs", "M2 Goal 2", "M3 Goal 3"] {
        assert!(created.contains(&format!("\n    {line}: ")), "{created}");
    }
    assert!(!created.contains("M4 "), "{created}");
    assert!(
        created.ends_with(&format!("\n    ...and 1 more\n{REMINDER}")),
        "{created}"
    );

    Ok(())
}
