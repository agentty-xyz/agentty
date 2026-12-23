//! The line of a task's own times that `get_task` shows.

use serde_json::{Value, json};

use super::{Fixture, MINUTE_MS, TestResult};
use crate::service::TASK_EVENTS;

/// One hour, in milliseconds.
const HOUR_MS: u64 = 60 * MINUTE_MS;

impl Fixture {
    /// Files an unclaimed task titled `title`.
    async fn filed(&self, title: &str) -> TestResult {
        self.ok(
            "create_task",
            json!({ "acceptance_criteria": ["It works"], "human_input": { "level": "none" }, "title": title, "brief": "", "milestone": 1, "claim": false }),
        )
        .await?;

        Ok(())
    }

    /// Returns the answer of `get_task` for task `number`.
    async fn read(&self, number: u64) -> TestResult<String> {
        self.ok("get_task", json!({ "number": number })).await
    }

    /// Calls `tool` with `arguments` on task 1, `minutes` after the last step.
    async fn step(&self, minutes: u64, tool: &str, mut arguments: Value) -> TestResult<String> {
        self.clock.advance(minutes * MINUTE_MS);
        arguments["number"] = json!(1);

        self.ok(tool, arguments).await
    }
}

/// Returns the line of `answer` that shows the task's times.
fn times(answer: &str) -> Option<&str> {
    answer.lines().find(|line| line.starts_with("Times "))
}

#[tokio::test]
async fn a_task_never_claimed_shows_its_lead_and_blocked_time_alone() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    fixture.filed("Add search").await?;

    // Act
    let fresh = fixture.read(1).await?;
    fixture
        .step(30, "block_task", json!({ "reason": "The vendor's key" }))
        .await?;
    fixture.clock.advance(HOUR_MS);
    let blocked = fixture.read(1).await?;
    fixture
        .step(15, "cancel_task", json!({ "reason": "Not needed" }))
        .await?;
    fixture.clock.advance(HOUR_MS);
    let canceled = fixture.read(1).await?;

    // Assert
    assert_eq!(
        times(&fresh),
        Some(
            "Times so far: lead 0m (from creation), never claimed, blocked 0m; claim churn 0 \
             (releases and takeovers)"
        )
    );
    assert_eq!(
        times(&blocked),
        Some(
            "Times so far: lead 1h30m (from creation), never claimed, blocked 1h; claim churn 0 \
             (releases and takeovers)"
        )
    );
    assert_eq!(
        times(&canceled),
        Some(
            "Times to its closing: lead 1h45m (from creation), never claimed, blocked 1h15m; \
             claim churn 0 (releases and takeovers)"
        )
    );

    Ok(())
}

#[tokio::test]
async fn a_tasks_times_count_the_events_its_answer_leaves_out() -> TestResult {
    // Arrange: every event the times follow from is older than the latest
    // ones the answer lists.
    let fixture = Fixture::new().await?;
    fixture.filed("Add search").await?;
    let claim = fixture.step(120, "claim_task", json!({})).await?;
    let first = super::claim_id_of(&claim)?;
    fixture
        .step(10, "block_task", json!({ "reason": "The vendor's key" }))
        .await?;
    fixture.step(180, "unblock_task", json!({})).await?;
    fixture
        .step(10, "release_task", json!({ "claim_id": first }))
        .await?;
    let claim = fixture.step(40, "claim_task", json!({})).await?;
    let second = super::claim_id_of(&claim)?;
    for index in 0..TASK_EVENTS {
        fixture
            .step(
                0,
                "add_note",
                json!({ "claim_id": second, "note": format!("Step {index}") }),
            )
            .await?;
    }

    // Act
    let open = fixture.read(1).await?;
    fixture
        .step(
            60,
            "finish_task",
            json!({ "claim_id": second, "criteria_met": [1], "summary": "Added search" }),
        )
        .await?;
    fixture.clock.advance(HOUR_MS);
    let done = fixture.read(1).await?;

    // Assert
    let listed = format!("Latest events, oldest first ({TASK_EVENTS}):");
    assert!(open.contains(&listed), "{open}");
    assert!(!open.contains("task_claimed"), "{open}");
    assert_eq!(
        times(&open),
        Some(
            "Times so far: lead 6h (from creation), waiting 2h (before the first claim), cycle 4h \
             (from the first claim), blocked 3h; claim churn 1 (releases and takeovers)"
        )
    );
    assert!(done.contains(&listed), "{done}");
    assert_eq!(
        times(&done),
        Some(
            "Times to its closing: lead 7h (from creation), waiting 2h (before the first claim), \
             cycle 5h (from the first claim), blocked 3h; claim churn 1 (releases and takeovers)"
        )
    );

    Ok(())
}
