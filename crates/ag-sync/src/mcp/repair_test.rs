//! Repairs, the open bugs that follow up work that landed: where
//! `project_context` and `report_worker` offer them, when they lose their
//! priority, and what the second report of one failure is told.

use serde_json::{Value, json};

use super::released::{self, WIDGETS};
use super::worker::report;
use super::{Fixture, TestResult, claim_id_of};
use crate::mcp::prompt;
use crate::mcp::server::INSTRUCTIONS;
use crate::mcp::tool::tools;
use crate::service::DEFAULT_PLANNER_MODEL;
use crate::service::test_support::STALE_AFTER_MS;

/// The run that shows the suite's failures.
const RUN: &str = "https://ci.example/runs/7";

/// How the group of the repairs starts, up to its count.
const GROUP: &str = "\nFix first, bugs that follow up finished work, which broke after it landed: \
                     claim them from the top, before any other ready task. Check the failure \
                     against its found_in before you fix anything; when the report is wrong, \
                     cancel the bug with cancel_task or change its kind with edit_task_kind (";

/// Returns a fixture whose project lists [`WIDGETS`] and has a second
/// milestone after the first, with `landed` done tasks, #1 and on, and one
/// more, open, in the first milestone, which is ready to take.
async fn fixture(landed: u64) -> TestResult<Fixture> {
    let fixture = released::fixture().await?;
    fixture
        .ok("create_milestone", json!({ "title": "Operate" }))
        .await?;
    for number in 1..=landed + 1 {
        fixture.file(&format!("Part{number}"), &json!({})).await?;
    }
    for number in 1..=landed {
        fixture.land(number).await?;
    }

    Ok(fixture)
}

/// Returns the rows of the group of the repairs in `context`, none when it is
/// left out.
fn fix_first(context: &str) -> Vec<&str> {
    context.split(GROUP).nth(1).map_or_default(|group| {
        group
            .lines()
            .skip(1)
            .take_while(|line| line.starts_with('#'))
            .collect()
    })
}

/// Returns the numbers `rows` start with.
fn numbers(rows: &[&str]) -> Vec<String> {
    rows.iter()
        .filter_map(|row| row.split_whitespace().next())
        .map(str::to_owned)
        .collect()
}

impl Fixture {
    /// Files a bug found in [`RUN`] that follows up the finished `number`, in
    /// the second milestone, with `extra` arguments.
    async fn break_after(&self, number: u64, extra: &Value) -> TestResult {
        let mut arguments = json!({
            "follows_up": number,
            "found_in": { "label": "run", "target": RUN },
            "kind": "bug",
            "milestone": 2,
        });
        if let (Some(arguments), Some(extra)) = (arguments.as_object_mut(), extra.as_object()) {
            arguments.extend(extra.clone());
        }

        self.file(&format!("Break{number}"), &arguments).await
    }

    /// Claims and finishes the task `number`.
    async fn land(&self, number: u64) -> TestResult {
        let claim_id = self.hold(number).await?;
        self.ok(
            "finish_task",
            json!({
                "claim_id": claim_id,
                "criteria_met": [1],
                "number": number,
                "summary": "Landed",
            }),
        )
        .await?;

        Ok(())
    }

    /// Returns the numbers of the repairs `project_context` lists first.
    async fn first(&self) -> TestResult<Vec<String>> {
        let context = self.ok("project_context", json!({})).await?;

        Ok(numbers(&fix_first(&context)))
    }

    /// Returns the task a report of a worker answers.
    async fn offered(&self) -> TestResult<String> {
        self.ok("report_worker", report("studio", "home", &json!({})))
            .await
    }
}

#[tokio::test]
async fn a_ready_repair_is_offered_before_all_other_work_across_milestones() -> TestResult {
    // Arrange: #2 is ready in the first milestone, and the repair #3 in the
    // second.
    let fixture = fixture(1).await?;
    fixture.break_after(1, &json!({})).await?;

    // Act
    let context = fixture.ok("project_context", json!({})).await?;
    let offered = fixture.offered().await?;

    // Assert
    assert_eq!(
        fix_first(&context),
        [format!(
            "#3 [unclaimed, bug, M2, {WIDGETS}] Break1 (follows #1) (found_in run: {RUN})"
        )],
        "{context}"
    );
    let (_, ready) = context.split_once("\nReady to take").unwrap_or_default();
    assert!(ready.contains("\n#2 [unclaimed"), "{context}");
    assert!(!ready.contains("\n#3 [unclaimed"), "{context}");
    assert!(offered.contains("Next task: #3 Break1"), "{offered}");

    Ok(())
}

#[tokio::test]
async fn a_released_repair_is_listed_first_with_what_was_left_of_it() -> TestResult {
    // Arrange
    let fixture = fixture(1).await?;
    fixture.break_after(1, &json!({})).await?;
    fixture.hold(3).await?;
    fixture
        .ok(
            "edit_task_links",
            json!({ "add": [{ "label": "branch", "target": "fix-it" }], "number": 3 }),
        )
        .await?;
    fixture.abandon(&[3]).await?;

    // Act
    let context = fixture.ok("project_context", json!({})).await?;

    // Assert
    let rows = fix_first(&context);
    assert_eq!(numbers(&rows), ["#3"], "{context}");
    assert!(
        rows[0].contains("(released by Sync: octocat's claim was quiet since ")
            && rows[0].ends_with("(latest link branch: fix-it)"),
        "{context}"
    );
    assert!(!context.contains("\nWork to resume"), "{context}");

    Ok(())
}

#[tokio::test]
async fn at_most_three_repairs_come_first_with_those_being_worked_on_counted() -> TestResult {
    // Arrange: #6 is ready, and #7 to #11 are repairs, the oldest first.
    let fixture = fixture(5).await?;
    for number in 1..=5 {
        fixture.break_after(number, &json!({})).await?;
    }
    let listed = |numbers: [&str; 3]| numbers.map(str::to_owned).to_vec();

    // Act
    let all_free = fixture.first().await?;
    let claim_id = fixture.hold(7).await?;
    let one_held = fixture.first().await?;
    let context = fixture.ok("project_context", json!({})).await?;
    fixture
        .ok(
            "add_note",
            json!({
                "claim_id": claim_id,
                "held_until": "2026-11-30",
                "note": "A person merges it",
                "number": 7,
            }),
        )
        .await?;
    let one_waits = fixture.first().await?;
    fixture.hold(8).await?;
    fixture.clock.advance(STALE_AFTER_MS + 1);
    let one_stale = fixture.first().await?;

    // Assert
    assert_eq!(all_free, listed(["#7", "#8", "#9"]));
    assert_eq!(one_held, ["#8", "#9"]);
    let (_, ready) = context.split_once("\nReady to take").unwrap_or_default();
    for left in ["#10", "#11"] {
        assert!(ready.contains(&format!("\n{left} [unclaimed")), "{context}");
    }
    assert_eq!(one_waits, listed(["#8", "#9", "#10"]));
    assert_eq!(one_stale, listed(["#9", "#10", "#11"]));

    Ok(())
}

#[tokio::test]
async fn a_repair_that_cannot_start_or_is_none_any_more_has_no_priority() -> TestResult {
    // Arrange: #7 to #11 fix #1 to #5: #7 is blocked, #8 waits on #6, #9 needs
    // an answer first, #10 is canceled, and #11 becomes ordinary work.
    let fixture = fixture(5).await?;
    let question = json!({
        "human_input": {
            "kind": "decision",
            "level": "required",
            "what": "Which way?",
            "when": "before_start",
        },
    });
    for (number, extra) in [
        (1, json!({})),
        (2, json!({ "depends_on": [6] })),
        (3, question),
        (4, json!({})),
        (5, json!({})),
    ] {
        fixture.break_after(number, &extra).await?;
    }
    fixture
        .ok(
            "block_task",
            json!({ "number": 7, "reason": "The vendor answers" }),
        )
        .await?;
    let ready = fixture.first().await?;

    // Act
    fixture
        .ok(
            "cancel_task",
            json!({ "number": 10, "reason": "The report is wrong" }),
        )
        .await?;
    fixture
        .ok("edit_task_kind", json!({ "kind": "task", "number": 11 }))
        .await?;
    let none = fixture.first().await?;
    let offered = fixture.offered().await?;
    fixture.ok("unblock_task", json!({ "number": 7 })).await?;
    let unblocked = fixture.first().await?;
    fixture
        .ok(
            "edit_milestone_dependencies",
            json!({ "add": [1], "number": 2 }),
        )
        .await?;
    let waiting = fixture.first().await?;

    // Assert
    assert_eq!(ready, ["#10", "#11"]);
    assert_eq!(none, Vec::<String>::new());
    assert!(offered.contains("Next task: #6 Part6"), "{offered}");
    assert_eq!(unblocked, ["#7"]);
    assert_eq!(waiting, Vec::<String>::new(), "its milestone waits");

    Ok(())
}

#[tokio::test]
async fn a_bug_that_follows_up_planned_work_or_names_no_evidence_has_no_priority() -> TestResult {
    // Arrange: #3 is a finished spike, and the bugs #4 and #5 follow up the
    // spike and the finished #1, the second without evidence.
    let fixture = fixture(1).await?;
    let spike = fixture
        .ok(
            "create_task",
            json!({
                "brief": "Try it",
                "claim": true,
                "human_input": { "level": "none" },
                "kind": "spike",
                "milestone": 1,
                "repository": WIDGETS,
                "spike": {
                    "hypothesis": "It holds",
                    "signal": "The test passes",
                    "time_box_hours": 2,
                },
                "title": "Try the cache",
            }),
        )
        .await?;
    fixture
        .ok(
            "finish_task",
            json!({
                "claim_id": claim_id_of(&spike)?,
                "number": 3,
                "outcome": "confirmed",
                "summary": "It holds",
            }),
        )
        .await?;
    fixture.break_after(3, &json!({})).await?;
    fixture
        .break_after(1, &json!({ "found_in": Value::Null }))
        .await?;

    // Act
    let first = fixture.first().await?;

    // Assert
    assert_eq!(first, Vec::<String>::new());

    Ok(())
}

#[tokio::test]
async fn the_second_report_of_a_failure_is_shown_the_first() -> TestResult {
    // Arrange
    let fixture = fixture(1).await?;
    fixture.break_after(1, &json!({})).await?;
    let again = |extra: Value| {
        let mut bug = json!({
            "acceptance_criteria": ["It works"],
            "brief": "",
            "claim": false,
            "follows_up": 1,
            "found_in": { "target": RUN },
            "human_input": { "level": "none" },
            "kind": "bug",
            "milestone": 2,
            "repository": WIDGETS,
            "title": "Clock runs backwards",
        });
        if let (Some(bug), Some(extra)) = (bug.as_object_mut(), extra.as_object()) {
            bug.extend(extra.clone());
        }

        bug
    };
    let unfiled = |mut bug: Value| {
        if let Some(bug) = bug.as_object_mut() {
            bug.remove("milestone");
            bug.remove("claim");
        }

        bug
    };

    // Act
    let (refused, text) = fixture
        .call(&fixture.octocat, "create_task", again(json!({})))
        .await?;
    let call = json!({ "milestone": 2, "tasks": [unfiled(again(json!({})))] });
    let (call_refused, call_text) = fixture.call(&fixture.octocat, "create_tasks", call).await?;
    let separate = fixture
        .ok("create_task", again(json!({ "not_duplicates": [3] })))
        .await?;

    // Assert
    let note = "An open bug that follows up the finished task your bug follows up counts as the \
                same failure, whatever its title and even when your bug depends on it.\nJudge \
                each one first:";
    assert!(refused, "{text}");
    assert!(text.contains("#3 [unclaimed, bug"), "{text}");
    assert!(text.contains(note), "{text}");
    assert!(text.ends_with("not_duplicates=[3]."), "{text}");
    assert!(call_refused, "{call_text}");
    assert!(call_text.contains(note), "{call_text}");
    assert!(call_text.ends_with("@1 not_duplicates=[3]"), "{call_text}");
    assert!(separate.contains("#4"), "{separate}");

    Ok(())
}

#[test]
fn the_texts_that_order_work_name_the_repairs_first() -> TestResult {
    // Arrange
    let tools = tools(DEFAULT_PLANNER_MODEL);
    let described = |name: &str| {
        tools
            .iter()
            .find(|tool| tool.name == name)
            .and_then(|tool| tool.description.as_deref())
            .unwrap_or_default()
    };
    let work = serde_json::to_string(&prompt::get(prompt::WORK_TASKS, None, None, true)?)?;

    for (text, rule) in [
        (
            INSTRUCTIONS,
            "first the top of \"Fix first\", then of \"Work to resume\", then of \"Ready to take\"",
        ),
        (
            described("project_context"),
            "Its \"Fix first\" lists bugs that follow up finished work: claim them from the top \
             before any other ready task, and check the failure against found_in first.",
        ),
        (
            described("report_worker"),
            "in each the bugs to fix first, then the work to resume, then the rest",
        ),
        (
            described("create_task"),
            "whether a person or a red run on the default branch shows it, give the bug follows_up",
        ),
        (
            described("create_tasks"),
            "Two bugs of one call that follow up the same finished task are refused too, and a \
             bug that follows up the same finished task as an open bug passes only with \
             not_duplicates, not with depends_on.",
        ),
        (
            described("create_task"),
            "the bug then gets no priority, so claim it at once if the failure blocks merging",
        ),
        (
            work.as_str(),
            "then claim from the top of \\\"Fix first\\\", bugs in work that landed, then from \
             the top of \\\"Work to resume\\\"",
        ),
        (
            work.as_str(),
            "check the failure against found_in before it fixes anything",
        ),
    ] {
        // Act and assert
        assert!(text.contains(rule), "{rule}: {text}");
    }

    Ok(())
}
