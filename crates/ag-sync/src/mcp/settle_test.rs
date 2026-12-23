//! Claims to settle: what a refused claim, a refused creation, and a worker's
//! report say about them, and that every call they name succeeds.

use serde_json::{Value, json};

use super::worker::report;
use super::{Fixture, MINUTE_MS, TestResult, claim_id_of};
use crate::mcp::McpCaller;

/// Two days, in milliseconds: longer than a claim may stay quiet.
const TWO_DAYS_MS: u64 = 2 * 24 * 60 * MINUTE_MS;

/// The repository of the worker's tasks.
const WIDGETS: &str = "octo/widgets";

/// Returns the arguments of a creation of `title` that claims it, or not.
fn creation(title: &str, claim: bool, extra: &Value) -> Value {
    let mut arguments = json!({
        "acceptance_criteria": ["It works"],
        "brief": "Goal",
        "claim": claim,
        "human_input": { "level": "none" },
        "milestone": 1,
        "title": title,
    });
    if let (Some(arguments), Some(extra)) = (arguments.as_object_mut(), extra.as_object()) {
        arguments.extend(extra.clone());
    }

    arguments
}

impl Fixture {
    /// Calls `tool` as `octocat` and returns the text of its refusal.
    async fn refused(&self, tool: &str, arguments: Value) -> TestResult<String> {
        match self.call(&self.octocat, tool, arguments).await? {
            (true, text) => Ok(text),
            (false, text) => Err(format!("{tool} passed: {text}").into()),
        }
    }

    /// Makes an answer that a person must give before the start of task
    /// `number` required.
    async fn gate(&self, number: u64) -> TestResult {
        self.ok(
            "edit_task",
            json!({
                "number": number,
                "human_input": {
                    "level": "required",
                    "kind": "decision",
                    "when": "before_start",
                    "what": "Name the flag",
                },
            }),
        )
        .await?;

        Ok(())
    }
}

#[tokio::test]
async fn a_refused_claim_names_each_old_claim_and_the_calls_that_settle_it() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    fixture.claimed("Add search").await?;
    fixture
        .ok(
            "edit_task_links",
            json!({ "number": 1, "add": [{ "label": "branch", "target": "add-search" }] }),
        )
        .await?;
    fixture
        .ok("create_task", creation("Add export", false, &json!({})))
        .await?;
    fixture.clock.advance(TWO_DAYS_MS);

    // Act
    let refused = fixture
        .refused("claim_task", json!({ "number": 2 }))
        .await?;

    // Assert
    assert_eq!(
        refused,
        "Nothing was claimed. Before you start other work, settle these claims of your account in \
         this project, stale for over 24 hours:\n#1 [stale, M1] Add search (held by octocat in \
         session \"api\", last active 2026-11-24T10:00:00Z) (latest link branch: add-search)\n    \
         claim_task number=1 takeover=true, or block_task number=1\nAfter claim_task, use the new \
         claim_id it answers: finish_task if the work is done, release_task with a note on where \
         it stands, or add_note with held_until to keep it until a date.\nCall only block_task, \
         with a reason and check_at, the date to look again, when the work waits on someone or \
         something no session can hurry.\nA claim may belong to another session of your account: \
         ask your user when you are unsure, and never end work you know goes on. When nobody \
         answers, take the claim over and release it with a note: the task keeps its notes and \
         links. Then claim again."
    );

    Ok(())
}

#[tokio::test]
async fn a_refused_creation_files_nothing_and_says_how_to_file_it_unclaimed() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    fixture.claimed("Add search").await?;
    fixture.clock.advance(TWO_DAYS_MS);

    // Act
    let refused = fixture
        .refused("create_task", creation("Add export", true, &json!({})))
        .await?;
    let filed = fixture
        .ok("create_task", creation("Add export", false, &json!({})))
        .await?;

    // Assert
    assert!(
        refused.starts_with(
            "Nothing was filed or claimed. To file the task without starting it, call create_task \
             again with claim=false. To start it, first settle these claims of your account in \
             this project, stale for over 24 hours:\n#1 [stale, M1] Add search"
        ),
        "{refused}"
    );
    assert!(
        refused.ends_with("Then call create_task again."),
        "{refused}"
    );
    assert!(filed.starts_with("Created #2"), "{filed}");

    Ok(())
}

#[tokio::test]
async fn a_long_list_of_old_claims_is_capped_and_counts_the_rest() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    for title in [
        "Add search",
        "Speed up diffs",
        "Rotate keys",
        "Draw icons",
        "Trim logs",
        "Cache fonts",
    ] {
        fixture.claimed(title).await?;
    }
    fixture.clock.advance(TWO_DAYS_MS);

    // Act
    let refused = fixture
        .refused("create_task", creation("Export a report", true, &json!({})))
        .await?;

    // Assert
    assert!(
        refused.contains("#5 [stale, M1] Trim logs") && !refused.contains("Cache fonts"),
        "{refused}"
    );
    assert!(
        refused.contains("\n...and 1 more, named once these are settled.\n"),
        "{refused}"
    );

    Ok(())
}

#[tokio::test]
async fn every_call_the_refusal_names_succeeds() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    for title in ["Add search", "Speed up diffs", "Rotate keys", "Draw icons"] {
        fixture.claimed(title).await?;
    }
    fixture.clock.advance(TWO_DAYS_MS);
    let mut claim_ids = Vec::new();

    // Act
    for number in 1..=3 {
        let taken = fixture
            .ok("claim_task", json!({ "number": number, "takeover": true }))
            .await?;
        claim_ids.push(claim_id_of(&taken)?);
    }
    fixture
        .ok(
            "finish_task",
            json!({ "number": 1, "claim_id": claim_ids[0], "summary": "Done", "criteria_met": [1] }),
        )
        .await?;
    fixture
        .ok(
            "release_task",
            json!({ "number": 2, "claim_id": claim_ids[1], "note": "Half done" }),
        )
        .await?;
    fixture
        .ok(
            "add_note",
            json!({ "number": 3, "claim_id": claim_ids[2], "note": "Waits", "held_until": "2026-12-20" }),
        )
        .await?;
    fixture
        .ok(
            "block_task",
            json!({ "number": 4, "reason": "The vendor answers", "check_at": "2026-12-20" }),
        )
        .await?;
    fixture.clock.advance(TWO_DAYS_MS);
    let created = fixture
        .ok("create_task", creation("Add export", true, &json!({})))
        .await?;

    // Assert
    assert!(created.contains("claim_id: clm_"), "{created}");

    Ok(())
}

#[tokio::test]
async fn a_claim_that_waits_for_an_answer_names_only_calls_that_succeed() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    for title in ["Add search", "Speed up diffs"] {
        fixture.claimed(title).await?;
    }
    fixture.gate(1).await?;
    fixture.gate(2).await?;
    fixture.clock.advance(TWO_DAYS_MS);
    let create = || creation("Add export", true, &json!({}));

    // Act
    let refused = fixture.refused("create_task", create()).await?;
    let takeover = fixture
        .refused("claim_task", json!({ "number": 1, "takeover": true }))
        .await?;
    fixture
        .ok(
            "block_task",
            json!({ "number": 2, "reason": "The user names the flag", "check_at": "2026-12-20" }),
        )
        .await?;
    fixture
        .ok(
            "record_input",
            json!({ "number": 1, "text": "Call it search" }),
        )
        .await?;
    let answered = fixture.refused("create_task", create()).await?;
    fixture
        .ok("claim_task", json!({ "number": 1, "takeover": true }))
        .await?;
    fixture.ok("create_task", create()).await?;

    // Assert
    assert!(
        refused.contains(
            "\n    it waits for a person's answer: record_input number=1, or block_task number=1\n"
        ),
        "{refused}"
    );
    assert!(!refused.contains("takeover=true"), "{refused}");
    assert!(
        refused.contains("When nobody gives the answer a claim waits for, block its task"),
        "{refused}"
    );
    assert!(takeover.contains("Name the flag"), "{takeover}");
    assert!(
        answered.contains("claim_task number=1 takeover=true, or block_task number=1"),
        "{answered}"
    );
    assert!(!answered.contains("#2"), "{answered}");

    Ok(())
}

#[tokio::test]
async fn a_report_names_the_workers_old_claims_until_they_are_settled() -> TestResult {
    // Arrange: the worker left #1, and #2 is ready for it.
    let fixture = Fixture::new().await?;
    let keyless = McpCaller {
        project: None,
        ..fixture.octocat.clone()
    };
    fixture
        .ok("edit_project_repositories", json!({ "add": [WIDGETS] }))
        .await?;
    let studio = report("studio", "home", &json!({}));
    fixture
        .call(&keyless, "report_worker", studio.clone())
        .await?;
    let on_widgets = json!({ "repository": WIDGETS });
    fixture
        .ok(
            "create_task",
            creation(
                "Add search",
                true,
                &json!({ "repository": WIDGETS, "worker": "studio" }),
            ),
        )
        .await?;
    fixture
        .ok("create_task", creation("Add export", false, &on_widgets))
        .await?;
    fixture.clock.advance(TWO_DAYS_MS);
    let key = fixture.octocat.keyed().project.key.as_str().to_owned();

    // Act
    let unsettled = fixture
        .call(&keyless, "report_worker", studio.clone())
        .await?
        .1;
    fixture
        .ok(
            "claim_task",
            json!({ "project": key, "number": 1, "takeover": true, "worker": "studio" }),
        )
        .await?;
    let settled = fixture
        .call(&keyless, "report_worker", studio.clone())
        .await?
        .1;

    // Assert
    assert!(
        unsettled.contains(&format!(
            "\nNext task: none. Settle these claims of this worker first, stale for over 24 \
             hours, then report again: until then no task of their project is answered.\nIn \
             project {key}:\n#1 [stale, M1, {WIDGETS}] Add search (held by octocat on worker \
             \"studio\", last active 2026-11-24T10:00:00Z)\n    claim_task project={key} number=1 \
             takeover=true worker=studio, or block_task project={key} number=1\nAfter claim_task"
        )),
        "{unsettled}"
    );
    assert!(!unsettled.contains("#2"), "{unsettled}");
    assert!(settled.contains("Next task: #2 Add export"), "{settled}");

    Ok(())
}
