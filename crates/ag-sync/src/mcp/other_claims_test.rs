//! The claims an account still holds: how the answers of a claim, a finish,
//! and a release list them, how `project_context` marks them, and the texts
//! that ask a session to settle its own before it ends.

use ag_sync_types::limit::OTHER_CLAIMS_LISTED;
use serde_json::json;

use super::waits::member;
use super::{Fixture, INSTRUCTIONS, MINUTE_MS, On, SyncMcp, TestResult, claim_id_of};
use crate::mcp::{prompt, tool};
use crate::service::DEFAULT_PLANNER_MODEL;
use crate::service::test_support::{failing_service, hubot};

/// What every list of other claims ends with.
const RULE: &str = "Before your session ends, settle each of these that it took: finish_task, \
                    release_task with a note, block_task, or add_note with held_until. A claim \
                    with another session label may belong to a running session: leave it alone \
                    unless your session took it, your user says otherwise, or Sync refuses new \
                    work and names it.";

/// The words every list starts with.
const HEADING: &str = "Your account also holds";

impl Fixture {
    /// Creates the task `title`, claims it as `octocat`'s session `session`,
    /// and returns its `claim_id`.
    async fn claimed_by(&self, title: &str, session: &str) -> TestResult<String> {
        let text = self
            .ok(
                "create_task",
                json!({
                    "acceptance_criteria": ["It works"],
                    "brief": "Goal",
                    "claim": true,
                    "human_input": { "level": "none" },
                    "milestone": 1,
                    "session": session,
                    "title": title,
                }),
            )
            .await?;

        claim_id_of(&text)
    }
}

#[tokio::test]
async fn a_claim_a_finish_and_a_release_list_the_other_claims_of_the_account() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let search = fixture.claimed_by("Add search", "api").await?;
    fixture.claimed_by("Render diffs", "web").await?;
    let export = fixture.claimed_by("Export a report", "api").await?;
    fixture
        .ok(
            "add_note",
            json!({
                "claim_id": export,
                "number": 3,
                "note": "Waits for its review",
                "held_until": "2026-12-01",
            }),
        )
        .await?;
    let search_line = "#1 [in_progress, M1] Add search (held by octocat in session \"api\", last \
                       active 2026-11-24T10:00:00Z)";
    let diffs = "#2 [in_progress, M1] Render diffs (held by octocat in session \"web\", last \
                 active 2026-11-24T10:00:00Z)";
    let export = "#3 [in_progress (held until 2026-12-01), M1] Export a report (held by octocat \
                  in session \"api\", last active 2026-11-24T10:00:00Z)";

    // Act
    let claimed = fixture
        .ok(
            "claim_task",
            json!({ "number": 2, "takeover": true, "session": "web" }),
        )
        .await?;
    let diffs_claim = claim_id_of(&claimed)?;
    let finished = fixture
        .ok(
            "finish_task",
            json!({
                "claim_id": search,
                "criteria_met": [1],
                "number": 1,
                "summary": "Search works",
            }),
        )
        .await?;
    let released = fixture
        .ok(
            "release_task",
            json!({ "claim_id": diffs_claim, "number": 2 }),
        )
        .await?;

    // Assert
    let ends = |rows: &[&str]| {
        format!(
            "\n\n{HEADING} ({}):\n{}\n{RULE}",
            rows.len(),
            rows.join("\n")
        )
    };
    assert!(
        claimed.ends_with(&ends(&[search_line, export])),
        "{claimed}"
    );
    assert!(finished.ends_with(&ends(&[export, diffs])), "{finished}");
    assert_eq!(
        released,
        format!(
            "Released #2 Render diffs. It is unclaimed again.{}",
            ends(&[export])
        )
    );

    Ok(())
}

#[tokio::test]
async fn an_account_without_another_claim_gets_no_list_and_a_note_never_does() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let search = fixture.claimed_by("Add search", "api").await?;
    let diffs = fixture.claimed_by("Render diffs", "web").await?;

    // Act
    let noted = fixture
        .ok(
            "add_note",
            json!({ "claim_id": search, "number": 1, "note": "Half done" }),
        )
        .await?;
    fixture
        .ok("release_task", json!({ "claim_id": diffs, "number": 2 }))
        .await?;
    let hubot = member(&fixture, hubot()).await?;
    let (_, others) = fixture
        .call(&hubot, "claim_task", json!({ "number": 2 }))
        .await?;
    let released = fixture
        .ok("release_task", json!({ "claim_id": search, "number": 1 }))
        .await?;

    // Assert
    assert!(others.starts_with("You hold #2"), "{others}");
    for text in [noted, others, released] {
        assert!(!text.contains(HEADING), "{text}");
    }

    Ok(())
}

#[tokio::test]
async fn a_long_list_is_cut_and_counts_the_rest() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    for title in ["Search", "Diffs", "Export", "Import", "Login", "Billing"] {
        fixture.claimed_by(title, "web").await?;
        fixture.clock.advance(MINUTE_MS);
    }
    let last = fixture.claimed_by("Themes", "api").await?;

    // Act
    let released = fixture
        .ok("release_task", json!({ "claim_id": last, "number": 7 }))
        .await?;

    // Assert
    assert!(
        released.contains(&format!("{HEADING} (6):\n#1 ")),
        "{released}"
    );
    assert!(
        released.contains("\n...and 1 more; project_context lists them.\n"),
        "{released}"
    );
    assert_eq!(released.matches("(held by").count(), OTHER_CLAIMS_LISTED);

    Ok(())
}

#[tokio::test]
async fn an_answer_goes_without_the_list_when_the_claims_cannot_be_read() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let server = SyncMcp::new(failing_service(None), true);
    let caller = On {
        account: fixture.octocat.account.clone(),
        project: fixture.octocat.keyed().clone(),
    };

    // Act
    let text = server
        .with_other_claims(&caller, 1, "Finished #1.".to_owned())
        .await;

    // Assert
    assert_eq!(text, "Finished #1.");

    Ok(())
}

#[tokio::test]
async fn the_context_marks_the_live_claims_of_the_asking_account() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    fixture.claimed_by("Add search", "api").await?;

    // Act
    let own = fixture.ok("project_context", json!({})).await?;
    let (_, others) = fixture
        .call(&fixture.hubot, "project_context", json!({}))
        .await?;

    // Assert
    let row = "In progress (1):\n#1 [in_progress, M1] Add search (held by octocat in session \
               \"api\", last active 2026-11-24T10:00:00Z)";
    assert!(
        own.contains(&format!("{row} (your account's own)\n")),
        "{own}"
    );
    assert!(others.contains(&format!("{row}\n")), "{others}");

    Ok(())
}

#[test]
fn the_instructions_and_the_work_prompt_settle_every_claim_before_the_end() {
    // Arrange
    let arguments = json!({});

    // Act
    let work: String = prompt::get("work_tasks", arguments.as_object(), Some("hearth"), true)
        .expect("test operation should succeed")
        .messages
        .iter()
        .filter_map(|message| message.content.as_text().map(|text| text.text.clone()))
        .collect();

    // Assert
    assert!(
        INSTRUCTIONS.contains(
            "Before your session ends, settle every claim it took: finish it, release it with a \
             note, block its task, or mark it held. Leave the claims of other sessions alone."
        ),
        "{INSTRUCTIONS}"
    );
    assert!(
        work.contains(
            "settle every claim this session took: finish it, release it with a note, block its \
             task, or mark it held with add_note's held_until, and leave the claims of other \
             sessions alone. Then stop, and end with what ran"
        ) && work.contains("which claims stay held and why"),
        "{work}"
    );
}

#[test]
fn a_tool_states_each_rule_of_spikes_and_reviews_the_instructions_point_to() {
    // Arrange
    let tools = tool::tools(DEFAULT_PLANNER_MODEL);
    let rules = [
        (
            "create_task",
            "File research that tests a hypothesis as kind=spike, never as a checkpoint",
        ),
        (
            "create_task",
            "Work a spike on a branch `spike/<slug>` that you push and link with edit_task_links \
             under the label `spike branch`, never open a pull request for it, and stop at its \
             time box.",
        ),
        (
            "finish_task",
            "whatever it found, with its outcome, confirmed, refuted, or inconclusive, and its \
             findings as the summary",
        ),
        (
            "finish_task",
            "Its code is never promoted: what goes further is filed as new tasks.",
        ),
        (
            "finish_task",
            "A review is finished with review, what it found, and leads to no pull request: file \
             each task, bug, or spike a finding calls for with follows_up naming the review while \
             you hold it, inside the milestones that exist",
        ),
        (
            "finish_task",
            "A change of the roadmap itself, a new milestone, a reorder, a cancel, or a priority, \
             is never filed as a task or made by you: give it as a proposal",
        ),
        (
            "request_review",
            "Ask for the security lens after a change adds a direct dependency or more than 20 \
             packages to a lockfile",
        ),
    ];

    for (name, rule) in rules {
        // Act
        let description = tools
            .iter()
            .find(|tool| tool.name == name)
            .and_then(|tool| tool.description.as_deref())
            .unwrap_or_default();

        // Assert
        assert!(description.contains(rule), "{name}: {rule}");
    }
}
