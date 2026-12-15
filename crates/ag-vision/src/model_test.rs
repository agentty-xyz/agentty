//! The model choice: how `provider/model` parses, what it refuses, and the
//! agent it builds over the scripted model server.

use std::fs;
use std::num::{NonZeroU32, NonZeroU64};
use std::str::FromStr;
use std::time::Duration;

use ag_evaluation::scripted_model::{ScriptedModel, ScriptedReply};
use tempfile::TempDir;

use crate::agent::AgentRequest;
use crate::model::{InvalidModelChoice, ModelChoice};
use crate::test_support::review_answer;
use crate::tool::ReviewTree;

fn choice(text: &str) -> ModelChoice {
    ModelChoice::from_str(text).expect("a valid choice")
}

#[test]
fn a_choice_parses_and_displays_as_it_was_given_and_refuses_what_the_harness_refuses() {
    // Act
    let parsed = ModelChoice::from_str("openai-compatible/library/llama:8b");
    let malformed = ModelChoice::from_str("muse");
    let unknown = ModelChoice::from_str("chatgpt/gpt-6");

    // Assert
    assert_eq!(
        parsed.map(|choice| choice.to_string()),
        Ok("openai-compatible/library/llama:8b".to_owned())
    );
    assert_eq!(malformed, Err(InvalidModelChoice::Malformed));
    assert_eq!(unknown, Err(InvalidModelChoice::UnknownProvider));
}

#[test]
fn says_what_each_provider_needs() {
    // Arrange
    let cataloged = choice("muse/muse-spark-1.3-contributor");
    let local = choice("openai-compatible/example-model");
    let regional = choice("qwen/qwen-plus");

    // Act
    let needs = [&cataloged, &local, &regional]
        .map(|choice| (choice.requires_api_key(), choice.has_default_base_url()));

    // Assert
    assert_eq!(needs, [(true, true), (false, true), (true, false)]);
}

#[test]
fn a_provider_that_needs_a_key_or_an_endpoint_builds_no_agent_without_it() {
    // Act
    let keyless = choice("anthropic/claude-example").agent(None, None);
    let endpointless = choice("qwen/qwen-plus").agent(Some("example-key"), None);

    // Assert
    assert!(keyless.is_err());
    assert!(endpointless.is_err());
}

#[tokio::test]
async fn the_agent_reviews_on_the_chosen_model_at_the_given_endpoint() {
    // Arrange
    let (model, base_url) =
        ScriptedModel::serve(vec![ScriptedReply::answer(&review_answer(), 10_000, 0)])
            .await
            .expect("the loopback port should bind");
    let directory = TempDir::new().expect("a temporary directory");
    fs::write(directory.path().join("lib.rs"), "fn main() {}\n").expect("a source file");
    let agent = choice("muse/muse-spark-1.3-contributor")
        .agent(Some("example-key"), Some(&base_url))
        .expect("a valid agent");
    let request = AgentRequest {
        context_tokens: NonZeroU64::new(128_000).expect("a nonzero budget"),
        cost_limit_micro_usd: 250_000,
        input: "Review this pull request.".to_owned(),
        max_model_turns: NonZeroU32::new(4).expect("a nonzero limit"),
        max_wall_time: Duration::from_secs(60),
        tree: ReviewTree::new(directory.path()).expect("a review tree"),
    };

    // Act
    let run = agent.review(request).await;

    // Assert
    let output = run.result.expect("a review");
    assert_eq!(output.impact, ["Replaces password login with OAuth."]);
    assert!(run.cost_micro_usd.is_some_and(|cost| cost > 0));
    let requests = model.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["model"], "muse-spark-1.3-contributor");
}

#[tokio::test]
async fn an_openai_compatible_model_needs_no_key() {
    // Arrange
    let (model, base_url) =
        ScriptedModel::serve(vec![ScriptedReply::answer(&review_answer(), 10_000, 0)])
            .await
            .expect("the loopback port should bind");
    let directory = TempDir::new().expect("a temporary directory");
    let agent = choice("openai-compatible/example-model")
        .agent(None, Some(&base_url))
        .expect("a valid agent");
    let request = AgentRequest {
        context_tokens: NonZeroU64::new(128_000).expect("a nonzero budget"),
        cost_limit_micro_usd: 250_000,
        input: "Review this pull request.".to_owned(),
        max_model_turns: NonZeroU32::new(4).expect("a nonzero limit"),
        max_wall_time: Duration::from_secs(60),
        tree: ReviewTree::new(directory.path()).expect("a review tree"),
    };

    // Act
    let run = agent.review(request).await;

    // Assert
    assert!(run.result.is_ok(), "{:?}", run.result.err());
    assert_eq!(run.cost_micro_usd, None);
    assert_eq!(model.requests()[0]["model"], "example-model");
}
