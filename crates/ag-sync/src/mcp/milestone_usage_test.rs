//! What `get_milestone` and a host's read of a milestone show of the usage its
//! tasks reported.

use ag_sync_types::usage::{MilestoneTotal, MilestoneUsage, Total};
use serde_json::{Value, json};

use super::{Fixture, TestResult};
use crate::domain::dependency::DependencyChange;

/// Files the task `title` under milestone 1.
async fn file(fixture: &Fixture, title: &str) -> TestResult {
    fixture
        .ok(
            "create_task",
            json!({
                "acceptance_criteria": ["It works"],
                "brief": "Goal",
                "claim": false,
                "human_input": { "level": "none" },
                "milestone": 1,
                "title": title,
            }),
        )
        .await?;

    Ok(())
}

/// Returns the lines `get_milestone` answers of milestone 1 between its
/// counts and its goal.
async fn usage_lines(fixture: &Fixture) -> TestResult<String> {
    let read = fixture.ok("get_milestone", json!({ "number": 1 })).await?;
    let from = read.find("Milestone usage").ok_or("no usage line")?;
    let usage = read[from..].split("\nGoal:").next().unwrap_or_default();

    Ok(usage.to_owned())
}

#[tokio::test]
async fn get_milestone_shows_each_sum_with_how_many_of_its_tasks_reported_it() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    file(&fixture, "Add search").await?;
    let one = usage_lines(&fixture).await?;
    file(&fixture, "Sort the recipe list").await?;
    file(&fixture, "Print a shopping list").await?;
    let reports: [Value; 3] = [
        json!({ "number": 1, "source": "a", "input_tokens": 100, "basis": "measured" }),
        json!({ "number": 1, "source": "b", "input_tokens": 20, "cpu_seconds": 0 }),
        json!({ "number": 2, "source": "a", "input_tokens": 3, "basis": "estimated" }),
    ];
    for report in reports {
        fixture.ok("report_usage", report).await?;
    }

    // Act
    let usage = usage_lines(&fixture).await?;

    // Assert
    assert_eq!(one, "Milestone usage: not reported (0 of 1 task)");
    assert_eq!(
        usage,
        "Milestone usage, added up over the tasks that reported it, so at least:\n- input_tokens: \
         123 from 3 sources (1 measured, 1 estimated, 1 basis not stated), 2 of 3 tasks\n- \
         cpu_seconds: 0 from 1 source (1 basis not stated), 1 of 3 tasks\n- not reported (0 of 3 \
         tasks): cached_input_tokens, output_tokens, active_seconds, memory_gb_seconds"
    );

    Ok(())
}

#[tokio::test]
async fn a_page_reads_a_milestone_with_its_usage_and_the_answer_to_a_change_leaves_it_out()
-> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    file(&fixture, "Add search").await?;
    file(&fixture, "Sort the recipe list").await?;
    fixture
        .ok(
            "report_usage",
            json!({ "number": 2, "source": "a", "output_tokens": 9 }),
        )
        .await?;
    let other = fixture
        .ok(
            "create_milestone",
            json!({ "title": "Later", "goal": "Later", "acceptance_criteria": ["It works"] }),
        )
        .await?;

    // Act
    let project = fixture.octocat.keyed();
    let read = fixture.service.milestone(project, 1).await;
    let changed = fixture
        .service
        .edit_milestone_dependencies(
            project,
            &fixture.octocat.account,
            2,
            (
                DependencyChange {
                    add: vec![1],
                    remove: Vec::new(),
                },
                None,
            ),
        )
        .await;

    // Assert
    let read = read.map_err(|error| format!("{error:?}"))?;
    let changed = changed.map_err(|error| format!("{error:?}"))?;
    assert!(other.contains("Created M2"), "{other}");
    assert_eq!(
        read.usage,
        Some(MilestoneUsage {
            output_tokens: Some(MilestoneTotal {
                tasks: 1,
                total: Total {
                    estimated: 0,
                    sources: 1,
                    sum: 9,
                    unstated: 1,
                },
            }),
            tasks: 2,
            ..MilestoneUsage::default()
        })
    );
    assert_eq!(changed.usage, None);

    Ok(())
}
