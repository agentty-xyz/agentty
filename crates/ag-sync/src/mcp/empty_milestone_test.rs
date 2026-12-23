//! The milestones with no open task in `project_context`: listed with why each
//! is open, who decides its close, and at most the number the group holds.

use serde_json::json;

use super::super::McpCaller;
use super::{Fixture, TestResult};
use crate::service::CONTEXT_EMPTY_MILESTONES;
use crate::service::test_support::{OWNER, PROJECT_KEY, STRANGER, access};

#[tokio::test]
async fn project_context_lists_a_milestone_whose_last_open_task_moved_out() -> TestResult {
    // Arrange: M1 has a criterion, its task #1 is done, and #2 moved to M2.
    let fixture = Fixture::new().await?;
    let claim_id = fixture.claimed("Add search").await?;
    fixture.claimed("Write the guide").await?;
    for (tool, arguments) in [
        (
            "edit_milestone",
            json!({ "number": 1, "acceptance_criteria": ["It ships"] }),
        ),
        (
            "finish_task",
            json!({ "number": 1, "claim_id": claim_id, "summary": "Done", "criteria_met": [1] }),
        ),
        ("create_milestone", json!({ "title": "Next" })),
        ("set_task_milestone", json!({ "number": 2, "milestone": 2 })),
    ] {
        fixture.ok(tool, arguments).await?;
    }

    // Act
    let context = fixture.ok("project_context", json!({})).await?;

    // Assert
    assert!(
        context.contains(
            "\nMilestones with no open task (1); call close_milestone for none before your user \
             decides:\nM1 Oven and diffs\n    It has criteria and done work, but no closing check \
             since: Sync files one after 2026-11-25T10:00:00Z unless it changes first. Leave it, \
             or create_task for what is missing.\n\nWaiting on others"
        ),
        "{context}"
    );

    Ok(())
}

#[tokio::test]
async fn a_member_who_may_not_decide_a_close_reads_who_does_and_the_group_is_cut() -> TestResult {
    // Arrange: the owner's M1 and a page of milestones after it, the first of
    // them created by `hubot`, and no task.
    let fixture = Fixture::new().await?;
    fixture.admit_hubot().await?;
    let hubot = McpCaller {
        project: Some(
            access(STRANGER, OWNER, PROJECT_KEY).map_err(|refusal| format!("{refusal:?}"))?,
        ),
        ..fixture.hubot.clone()
    };
    for number in 0..=CONTEXT_EMPTY_MILESTONES {
        let caller = if number == 0 {
            &hubot
        } else {
            &fixture.octocat
        };
        let (refused, answer) = fixture
            .call(
                caller,
                "create_milestone",
                json!({ "title": format!("Goal {number}") }),
            )
            .await?;
        assert!(!refused, "{answer}");
    }

    // Act
    let own = fixture.ok("project_context", json!({})).await?;
    let (_, member) = fixture.call(&hubot, "project_context", json!({})).await?;

    // Assert
    let count = format!(
        "Milestones with no open task ({})",
        CONTEXT_EMPTY_MILESTONES + 2
    );
    for context in [&own, &member] {
        assert!(context.contains(&count), "{context}");
        assert!(
            context.contains("...and 2 more; read one with get_milestone."),
            "{context}"
        );
    }
    assert!(!own.contains("created it"), "the owner closes any: {own}");
    assert!(
        member.contains(
            "M1 Oven and diffs\n    It has no task: file its first with create_task, or cancel it \
             with close_milestone. octocat created it, so its close is up to octocat or the \
             project's owner.\nM2 Goal 0\n    It has no task: file its first with create_task, or \
             cancel it with close_milestone.\nM3 Goal 1\n"
        ),
        "{member}"
    );

    Ok(())
}
