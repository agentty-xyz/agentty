//! The closing check through the tools: what the answers of the finish and the
//! cancel that end a milestone's last open task say, and how a check with a
//! gap waits for the work it misses.

use serde_json::json;

use super::{Fixture, TestResult, claim_id_of};

impl Fixture {
    /// Gives M1 one criterion, finishes its only task, and returns the answer.
    async fn finish_last_task(&self) -> TestResult<String> {
        self.ok(
            "edit_milestone",
            json!({ "number": 1, "acceptance_criteria": ["It ships"] }),
        )
        .await?;
        let claim_id = self.claimed("Add search").await?;

        self.ok(
            "finish_task",
            json!({ "number": 1, "claim_id": claim_id, "summary": "Done", "criteria_met": [1] }),
        )
        .await
    }

    /// Claims task `number` and returns its `claim_id`.
    async fn take(&self, number: u64) -> TestResult<String> {
        claim_id_of(&self.ok("claim_task", json!({ "number": number })).await?)
    }
}

#[tokio::test]
async fn a_check_with_a_gap_waits_for_the_missing_work_and_then_closes_the_milestone() -> TestResult
{
    // Arrange
    let fixture = Fixture::new().await?;
    let filed = fixture.finish_last_task().await?;
    let claim_id = fixture.take(2).await?;

    // Act
    let refused = fixture
        .call(
            &fixture.octocat,
            "finish_task",
            json!({ "number": 2, "claim_id": claim_id, "summary": "Gap", "criteria_met": [] }),
        )
        .await?;
    let missing = fixture.claimed("Ship the build").await?;
    fixture
        .ok("edit_task_dependencies", json!({ "number": 2, "add": [3] }))
        .await?;
    fixture
        .ok(
            "release_task",
            json!({ "number": 2, "claim_id": claim_id, "note": "Waits on #3" }),
        )
        .await?;
    let landed = fixture
        .ok(
            "finish_task",
            json!({ "number": 3, "claim_id": missing, "summary": "Done", "criteria_met": [1] }),
        )
        .await?;
    let claim_id = fixture.take(2).await?;
    let closed = fixture
        .ok(
            "finish_task",
            json!({ "number": 2, "claim_id": claim_id, "summary": "Holds", "criteria_met": [1] }),
        )
        .await?;

    // Assert
    assert!(
        filed.contains("so Sync filed #2, its closing check. M1 stays open until #2 is finished"),
        "{filed}"
    );
    assert!(
        refused.0
            && refused
                .1
                .contains("File the missing work as tasks in its milestone"),
        "{refused:?}"
    );
    assert!(landed.contains("Now ready to take: #2."), "{landed}");
    assert!(!landed.contains("so Sync filed"), "{landed}");
    assert!(
        closed.contains("is closed as done")
            && closed.ends_with("Acceptance criteria confirmed: 1 of 1."),
        "{closed}"
    );

    Ok(())
}

#[tokio::test]
async fn no_session_files_or_claims_a_task_under_the_label_of_a_check() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let task = json!({
        "title": "Look alike", "brief": "Do it", "acceptance_criteria": ["It works"],
        "human_input": { "level": "none" },
    });
    let mut created = task.clone();
    created["milestone"] = json!(1);
    created["session"] = json!("closing check");
    created["claim"] = json!(false);
    let mut claimed = created.clone();
    claimed["claim"] = json!(true);
    let calls = [
        ("create_task", created),
        ("create_task", claimed),
        (
            "create_tasks",
            json!({ "milestone": 1, "session": "closing check", "tasks": [task] }),
        ),
    ];

    for (tool, arguments) in calls {
        // Act
        let (refused, answer) = fixture.call(&fixture.octocat, tool, arguments).await?;

        // Assert
        assert!(
            refused && answer.contains("session must not be `closing check`"),
            "{tool}: {answer}"
        );
    }

    Ok(())
}

#[tokio::test]
async fn a_canceled_check_answers_that_the_milestone_stays_open() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    fixture.finish_last_task().await?;

    // Act
    let canceled = fixture
        .ok("cancel_task", json!({ "number": 2, "reason": "Skipped" }))
        .await?;

    // Assert
    assert!(
        canceled.contains("stays open with no open task")
            && canceled.contains("close_milestone decides it"),
        "{canceled}"
    );

    Ok(())
}
