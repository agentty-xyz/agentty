//! Review agent tests against the scripted OpenAI-compatible model server:
//! the tool loop over a real tree, the typed answer, usage and cost, and
//! every limit that stops a run.

use std::fs;
use std::num::{NonZeroU32, NonZeroU64};
use std::time::Duration;

use ag_evaluation::scripted_model::{ScriptedModel, ScriptedReply};
use ag_harness::model::ReasoningEffort;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::agent::{
    AgentRequest, AgentRun, Failure, Finding, OTHER_TOOL_CALLS, ReviewOutput, Severity,
    review_schema_value,
};
use crate::test_support::{MODEL, agent, review_answer as answer};
use crate::tool::ReviewTree;

/// A tree with one source file.
fn tree() -> (TempDir, ReviewTree) {
    let directory = TempDir::new().expect("a temporary directory");
    fs::create_dir(directory.path().join("src")).expect("the source directory");
    fs::write(
        directory.path().join("src/login.rs"),
        "fn login() {\n    oauth_login();\n}\n",
    )
    .expect("the source file");
    let tree = ReviewTree::new(directory.path()).expect("a review tree");

    (directory, tree)
}

fn request(tree: ReviewTree) -> AgentRequest {
    AgentRequest {
        context_tokens: NonZeroU64::new(128_000).expect("a nonzero budget"),
        cost_limit_micro_usd: 250_000,
        input: "Review this pull request.".to_owned(),
        max_model_turns: NonZeroU32::new(24).expect("a nonzero limit"),
        max_wall_time: Duration::from_secs(60),
        tree,
    }
}

async fn run(
    replies: Vec<ScriptedReply>,
    request: impl FnOnce(ReviewTree) -> AgentRequest,
) -> (AgentRun, Vec<Value>) {
    let (model, base_url) = ScriptedModel::serve(replies)
        .await
        .expect("the loopback port should bind");
    let agent = agent(&base_url, None);
    let (_directory, tree) = tree();

    let run = agent.review(request(tree)).await;

    (run, model.requests())
}

fn reason(run: &AgentRun) -> Option<(Failure, bool)> {
    run.result
        .as_ref()
        .err()
        .map(|failure| (failure.reason, failure.retryable))
}

#[tokio::test]
async fn reviews_with_every_tool_and_returns_typed_output_with_its_cost() {
    // Arrange
    let replies = vec![
        ScriptedReply::tool_call("list_directory", &json!({ "path": "src" }), 10_000, 0),
        ScriptedReply::tool_call(
            "read_file",
            &json!({ "path": "src/login.rs" }),
            12_000,
            10_000,
        ),
        ScriptedReply::tool_call(
            "search_text",
            &json!({ "pattern": "oauth_login" }),
            14_000,
            12_000,
        ),
        ScriptedReply::tool_call("bash", &json!({ "command": "ls" }), 15_000, 14_000),
        ScriptedReply::answer(&answer(), 16_000, 15_000),
    ];

    // Act
    let (run, requests) = run(replies, request).await;

    // Assert
    assert_eq!(
        run.result.expect("a typed answer"),
        ReviewOutput {
            findings: vec![Finding {
                end_line: Some(2),
                file: "src/login.rs".to_owned(),
                severity: Severity::High,
                start_line: Some(2),
                text: "The OAuth callback is never verified.".to_owned(),
            }],
            impact: vec!["Replaces password login with OAuth.".to_owned()],
        }
    );
    assert_eq!(run.model_turns, 5);
    // 16,000 uncached input at $0.10, 51,000 cached at $0.002, and 460
    // output at $0.20 per million tokens.
    assert_eq!(run.cost_micro_usd, Some(1_794));
    assert_eq!(
        run.tool_calls.into_iter().collect::<Vec<_>>(),
        [
            ("list_directory".to_owned(), 1),
            (OTHER_TOOL_CALLS.to_owned(), 1),
            ("read_file".to_owned(), 1),
            ("search_text".to_owned(), 1),
        ]
    );
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[0]["model"], MODEL);
    assert_eq!(requests[0]["max_completion_tokens"], 8_192);
    assert_eq!(
        requests[0]["tools"]
            .as_array()
            .expect("the tools")
            .iter()
            .map(|tool| tool["function"]["name"].clone())
            .collect::<Vec<_>>(),
        ["list_directory", "read_file", "search_text"]
    );
    let last = requests[4].to_string();
    assert!(last.contains("oauth_login();"));
    assert!(last.contains("login.rs"));
}

#[tokio::test]
async fn stops_when_the_cost_cap_is_reached_mid_review() {
    // Arrange: the first answer alone costs $0.005 against a $0.004 cap.
    let replies = vec![
        ScriptedReply::tool_call("list_directory", &json!({}), 50_000, 0),
        ScriptedReply::answer(&answer(), 2_000, 0),
    ];

    // Act
    let (run, requests) = run(replies, |tree| AgentRequest {
        cost_limit_micro_usd: 4_000,
        ..request(tree)
    })
    .await;

    // Assert
    assert_eq!(reason(&run), Some((Failure::CostLimit, false)));
    assert_eq!(requests.len(), 1);
    assert_eq!(run.model_turns, 1);
    assert_eq!(run.cost_micro_usd, Some(5_008));
}

#[tokio::test]
async fn stops_at_the_turn_limit() {
    // Arrange
    let replies = vec![ScriptedReply::tool_call(
        "list_directory",
        &json!({ "path": "" }),
        1_000,
        0,
    )];

    // Act
    let (run, requests) = run(replies, |tree| AgentRequest {
        max_model_turns: NonZeroU32::new(2).expect("a nonzero limit"),
        ..request(tree)
    })
    .await;

    // Assert
    assert_eq!(reason(&run), Some((Failure::TurnLimit, false)));
    assert_eq!(requests.len(), 2);
}

#[tokio::test]
async fn stops_at_the_wall_clock_limit() {
    // Arrange
    let replies = vec![ScriptedReply::answer(&answer(), 1_000, 0).after(Duration::from_secs(5))];

    // Act
    let (run, _) = run(replies, |tree| AgentRequest {
        max_wall_time: Duration::from_millis(200),
        ..request(tree)
    })
    .await;

    // Assert
    assert_eq!(reason(&run), Some((Failure::TimeLimit, false)));
}

#[tokio::test]
async fn fails_a_first_message_larger_than_the_context_budget() {
    // Arrange
    let replies = vec![ScriptedReply::answer(&answer(), 1_000, 0)];

    // Act
    let (run, requests) = run(replies, |tree| AgentRequest {
        context_tokens: NonZeroU64::new(9_000).expect("a nonzero budget"),
        input: "word ".repeat(20_000),
        ..request(tree)
    })
    .await;

    // Assert
    assert_eq!(reason(&run), Some((Failure::ContextLimit, false)));
    assert_eq!(requests.len(), 0);
}

#[tokio::test]
async fn fails_an_answer_that_never_matches_the_schema() {
    // Arrange
    let replies = vec![ScriptedReply::answer(
        &json!({ "review": "fine" }),
        1_000,
        0,
    )];

    // Act
    let (run, requests) = run(replies, request).await;

    // Assert
    assert_eq!(reason(&run), Some((Failure::InvalidOutput, false)));
    assert_eq!(requests.len(), 3);
}

#[tokio::test]
async fn classifies_model_errors_by_whether_a_retry_may_succeed() {
    // Arrange
    let unauthorized = vec![ScriptedReply::error(401, "bad key")];
    let unavailable = vec![ScriptedReply::error(503, "busy")];

    // Act
    let (unauthorized, _) = run(unauthorized, request).await;
    let (unavailable, _) = run(unavailable, request).await;

    // Assert
    assert_eq!(reason(&unauthorized), Some((Failure::Model, false)));
    assert_eq!(reason(&unavailable), Some((Failure::Model, true)));
}

#[tokio::test]
async fn fails_without_a_request_when_the_context_budget_cannot_hold_an_answer() {
    // Arrange
    let replies = vec![ScriptedReply::answer(&answer(), 1_000, 0)];

    // Act
    let (run, requests) = run(replies, |tree| AgentRequest {
        context_tokens: NonZeroU64::new(100).expect("a nonzero budget"),
        ..request(tree)
    })
    .await;

    // Assert
    assert_eq!(reason(&run), Some((Failure::Model, false)));
    assert_eq!(run.model_turns, 0);
    assert_eq!(run.cost_micro_usd, None);
    assert!(run.tool_calls.is_empty());
    assert_eq!(requests.len(), 0);
}

#[test]
fn schema_requires_every_field_and_allows_unknown_lines() {
    // Arrange
    let schema = review_schema_value();

    // Act
    let finding = &schema["properties"]["findings"]["items"];

    // Assert
    assert_eq!(schema["required"], json!(["impact", "findings"]));
    assert_eq!(
        finding["required"],
        json!(["severity", "file", "start_line", "end_line", "text"])
    );
    assert_eq!(
        finding["properties"]["severity"]["enum"],
        json!(["high", "medium"])
    );
    assert_eq!(
        finding["properties"]["start_line"]["type"],
        json!(["integer", "null"])
    );
}

#[tokio::test]
async fn sends_the_reasoning_effort_the_agent_was_built_with() {
    // Arrange
    let (model, base_url) = ScriptedModel::serve(vec![ScriptedReply::answer(&answer(), 1_000, 0)])
        .await
        .expect("the loopback port should bind");
    let agent = agent(&base_url, Some(ReasoningEffort::Low));
    let (_directory, tree) = tree();

    // Act
    let run = agent.review(request(tree)).await;

    // Assert
    assert!(run.result.is_ok(), "{:?}", run.result);
    assert_eq!(model.requests()[0]["reasoning_effort"], "low");
}
