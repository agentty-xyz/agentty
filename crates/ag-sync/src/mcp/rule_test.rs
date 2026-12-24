//! The owner's rules as a session meets them: at the start of
//! `project_context` and among the earlier decisions, as guidance that opens no
//! gate and that no tool can approve.

use ag_sync_types::limit::RULES_MAX;
use serde_json::{Value, json};

use super::{Fixture, TestResult, claim_id_of, tool};
use crate::body::{SetRule, TaskAction};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::pull_request::ClosedPullRequest;
use crate::service::test_support::{OWNER, STALE_AFTER_MS, actor};
use crate::service::{CONTEXT_RULES, CONTEXT_RULES_CHARS, DEFAULT_PLANNER_MODEL};

/// The question that every gated task of the suite asks and its rule answers.
const QUESTION: &str = "May the old store go?";

/// What the rules part of `project_context` says before the rules.
const GUIDANCE: &str = "guidance its owner approved, the latest first. Follow one where it fits \
                        your work. A rule answers no question, lifts no gate, and permits nothing \
                        by itself: record your own decision, or ask your user, as you would \
                        without it:\n";

impl Fixture {
    /// Approves the rule `text` on `question`, made from the decision `source`,
    /// as the owner's page does, and returns its `seq`.
    async fn rule(&self, question: &str, text: &str, source: Option<u64>) -> TestResult<u64> {
        let request = SetRule {
            actor: actor(),
            question: question.to_owned(),
            replaces: None,
            source,
            text: text.to_owned(),
        };
        let approved = self
            .service
            .set_rule(self.octocat.keyed(), &request)
            .await
            .map_err(|error| format!("{error:?}"))?;

        Ok(approved.rule.seq)
    }

    /// Files a task that asks [`QUESTION`] at `level`, due `when`, and has the
    /// owner approve a rule that says yes to it. Returns the `claim_id` of a
    /// task that is claimed when `claim` says so.
    async fn ruled(&self, (level, when): (&str, &str), claim: bool) -> TestResult<Option<String>> {
        let created = self
            .ok(
                "create_task",
                json!({
                    "acceptance_criteria": ["It works"], "brief": "Goal", "claim": claim,
                    "human_input": {
                        "level": level, "kind": "decision", "when": when, "what": QUESTION
                    },
                    "milestone": 1, "title": "Move to the new store",
                }),
            )
            .await?;
        self.rule(QUESTION, "Yes, whenever you like.", None).await?;

        claim.then(|| claim_id_of(&created)).transpose()
    }

    /// Calls `tool` as `octocat` and returns the text of its refusal.
    async fn unlifted(&self, tool: &str, arguments: Value) -> TestResult<String> {
        match self.call(&self.octocat, tool, arguments).await? {
            (true, text) => Ok(text),
            (false, text) => Err(format!("a rule opened {tool}: {text}").into()),
        }
    }
}

/// Returns the part of `context`, an answer of `project_context`, that lists
/// the rules, or nothing when it has none.
fn rules_of(context: &str) -> &str {
    context
        .find("\nRules of this project")
        .and_then(|start| context.get(start..))
        .and_then(|rest| rest.split_once("\n\nDefault project"))
        .map_or("", |(rules, _)| rules)
}

#[tokio::test]
async fn the_context_starts_with_the_live_rules_whole_and_the_latest_first() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let before = fixture.ok("project_context", json!({})).await?;
    fixture
        .rule("Which store?", "Prefer SQLite.\nAsk for more.", None)
        .await?;
    let revoked = fixture
        .rule("Which\nport?", "The first free one", None)
        .await?;
    let both = fixture.ok("project_context", json!({})).await?;

    // Act
    fixture
        .service
        .revoke_rule(
            fixture.octocat.keyed(),
            revoked,
            &TaskAction { actor: actor() },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;
    let one = fixture.ok("project_context", json!({})).await?;
    let history = fixture.ok("list_changes", json!({})).await?;

    // Assert
    assert_eq!(rules_of(&before), "");
    let store = "- [rule] approved by the owner admin, 2026-11-24: Which store?\n    Prefer \
                 SQLite.\n    Ask for more.";
    let port =
        "- [rule] approved by the owner admin, 2026-11-24: Which port?\n    The first free one\n";
    assert_eq!(
        rules_of(&both),
        format!("\nRules of this project (2), {GUIDANCE}{port}{store}")
    );
    assert!(
        both.lines()
            .nth(1)
            .is_some_and(|line| line.starts_with("Project acme"))
            && both
                .lines()
                .nth(3)
                .is_some_and(|line| line.starts_with("Rules of")),
        "only the project's name comes before them: {both}"
    );
    assert_eq!(
        rules_of(&one),
        format!("\nRules of this project (1), {GUIDANCE}{store}")
    );
    assert!(
        history.contains(" rule_set by admin\n    Which port?\n    The first free one\n")
            && history.contains(" rule_revoked by admin\n    Which port?\n"),
        "a revoked rule stays in the history: {history}"
    );

    Ok(())
}

#[tokio::test]
async fn the_context_keeps_the_rules_to_their_limits_and_counts_the_rest() -> TestResult {
    // Arrange
    let short = Fixture::new().await?;
    let long = Fixture::new().await?;
    for index in 0..RULES_MAX {
        short
            .rule(&format!("Question {index}?"), "Yes", None)
            .await?;
        long.rule(&"q".repeat(200), &"t".repeat(300), None).await?;
    }

    // Act
    let short = short.ok("project_context", json!({})).await?;
    let long = long.ok("project_context", json!({})).await?;

    // Assert
    let (short, long) = (rules_of(&short), rules_of(&long));
    assert_eq!(short.matches("- [rule] ").count(), CONTEXT_RULES);
    assert!(
        short.contains("Question 19?") && !short.contains("Question 9?"),
        "{short}"
    );
    let rest = |more: usize| {
        format!("\n...and {more} more; claim_task lists those on a question similar to its task's.")
    };
    assert!(short.ends_with(&rest(RULES_MAX - CONTEXT_RULES)), "{short}");
    assert!(long.chars().count() < CONTEXT_RULES_CHARS, "{long}");
    let shown = long.matches(&"t".repeat(300)).count();
    assert_eq!(shown, long.matches("- [rule] ").count(), "each is whole");
    assert!((1..CONTEXT_RULES).contains(&shown), "{long}");
    assert!(long.ends_with(&rest(RULES_MAX - shown)), "{long}");

    Ok(())
}

#[tokio::test]
async fn no_tool_approves_or_revokes_a_rule() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;

    // Act
    let named: Vec<String> = tool::tools(DEFAULT_PLANNER_MODEL)
        .into_iter()
        .map(|tool| tool.name.to_string())
        .filter(|name| name.contains("rule"))
        .collect();
    let recorded = fixture.claimed("Add search").await?;
    fixture
        .ok(
            "record_decision",
            json!({
                "number": 1, "claim_id": recorded, "question": "Which store?",
                "options": ["SQLite", "Files"], "choice": "SQLite", "reason": "One machine",
                "undo": "Change the flag", "settles_forecast": false,
            }),
        )
        .await?;
    let context = fixture.ok("project_context", json!({})).await?;

    // Assert
    assert_eq!(named, Vec::<String>::new());
    assert_eq!(rules_of(&context), "", "a decision is no rule by itself");

    Ok(())
}

#[tokio::test]
async fn a_rule_lifts_no_gate_before_a_start_and_leaves_the_question_with_the_user() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    fixture.ruled(("required", "before_start"), false).await?;

    // Act
    let claim = fixture
        .unlifted("claim_task", json!({ "number": 1 }))
        .await?;
    let lowered = fixture
        .unlifted(
            "edit_task",
            json!({ "number": 1, "human_input": { "level": "none" } }),
        )
        .await?;
    let context = fixture.ok("project_context", json!({})).await?;
    let read = fixture.ok("get_task", json!({ "number": 1 })).await?;

    // Assert
    assert!(
        claim.starts_with("#1 needs a person's input before it starts"),
        "{claim}"
    );
    assert!(
        lowered.contains("edit_task can correct only its what"),
        "{lowered}"
    );
    assert!(
        context.contains("\nWaiting on you, ") && context.contains(&format!("input: {QUESTION}")),
        "{context}"
    );
    assert!(!read.contains("Answered by"), "{read}");

    Ok(())
}

#[tokio::test]
async fn a_rule_lifts_no_gate_at_a_landing_and_no_agent_settles_it_with_one() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let claim_id = fixture.ruled(("required", "at_landing"), true).await?;

    // Act
    let finished = fixture
        .unlifted(
            "finish_task",
            json!({
                "number": 1, "claim_id": claim_id, "criteria_met": [1], "summary": "Moved"
            }),
        )
        .await?;
    let settled = fixture
        .unlifted(
            "record_decision",
            json!({
                "number": 1, "claim_id": claim_id, "settles_forecast": true,
                "options": ["Yes", "No"], "choice": "Yes", "reason": "The rule says so",
                "undo": "Restore it",
            }),
        )
        .await?;

    // Assert
    assert!(finished.contains("needs a person's input"), "{finished}");
    assert!(settled.contains("Only a person answers"), "{settled}");

    Ok(())
}

#[tokio::test]
async fn a_rule_lets_no_merge_finish_a_task_whose_question_is_open() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    fixture.ruled(("certain", "at_landing"), true).await?;
    fixture
        .ok("edit_project_repositories", json!({ "add": ["acme/api"] }))
        .await?;
    fixture
        .ok(
            "set_task_repository",
            json!({ "number": 1, "repository": "acme/api" }),
        )
        .await?;
    fixture
        .ok(
            "edit_task_links",
            json!({ "number": 1, "add": [{ "target": "https://github.com/acme/api/pull/12" }] }),
        )
        .await?;
    let merged = ClosedPullRequest {
        closed_at_ms: TEST_NOW_MS,
        into_default_branch: true,
        merged: true,
        number: 12,
        repository: "acme/api".to_owned(),
    };

    // Act
    fixture
        .service
        .pull_request_closed(&merged, &[OWNER])
        .await
        .map_err(|error| format!("{error:?}"))?;
    let read = fixture.ok("get_task", json!({ "number": 1 })).await?;

    // Assert
    assert!(read.contains("\nState: in_progress\n"), "{read}");
    assert!(
        read.contains("The task stays open: the input it needs from a person is not recorded."),
        "the open question is what stops the merge: {read}"
    );

    Ok(())
}

#[tokio::test]
async fn a_rule_about_takeovers_allows_none() -> TestResult {
    // Arrange
    let fixture = Fixture::new().await?;
    let claim_id = fixture.claimed("Add search").await?;
    fixture
        .ok(
            "record_decision",
            json!({
                "number": 1, "claim_id": claim_id, "question": "Who takes over a quiet task?",
                "options": ["Anybody", "Nobody"], "choice": "Anybody", "reason": "Work goes on",
                "undo": "Release it", "settles_forecast": false, "topic": "takeover",
            }),
        )
        .await?;
    let decisions = fixture
        .service
        .recorded_decisions(fixture.octocat.keyed())
        .await
        .map_err(|error| format!("{error:?}"))?
        .decisions;
    fixture
        .rule(
            "Who takes over a quiet task?",
            "Anybody.",
            decisions.first().map(|decision| decision.seq),
        )
        .await?;
    fixture.clock.advance(STALE_AFTER_MS + 1);

    // Act
    let (refused, takeover) = fixture
        .call(
            &fixture.hubot,
            "claim_task",
            json!({ "number": 1, "takeover": true }),
        )
        .await?;

    // Assert
    assert!(
        refused && takeover.contains("`takeover`"),
        "only a standing decision allows it: {takeover}"
    );

    Ok(())
}
