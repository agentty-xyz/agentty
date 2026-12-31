//! Proofs of the cases for the final answer in the output format.

use ag_harness::provider::{ModelProvider, StructuredOutputMode};
use serde_json::json;
use wiremock::ResponseTemplate;

use crate::agent::{Model, Setup};
use crate::case::{self, case_named};
use crate::provider::{answer, call, completion, play, play_with, read_readme, router_template};

/// Locally served model of the OpenAI-compatible provider.
const LOCAL: Model<'static> = (ModelProvider::OpenAiCompatible, "local-model");

/// Model that states its answer as one JSON object.
const DEEPSEEK: Model<'static> = (ModelProvider::DeepSeek, "deepseek-flash");

/// Model of the Messages API.
const SONNET: Model<'static> = (ModelProvider::Anthropic, "claude-sonnet-5-5");

/// Settings that serve [`LOCAL`] from the scripted provider.
fn local_environment() -> Vec<(&'static str, String)> {
    vec![
        ("OPENAI_COMPATIBLE_BASE_URL", "{server}".to_string()),
        ("OPENAI_COMPATIBLE_CONTEXT_WINDOW", "128000".to_string()),
    ]
}

#[tokio::test]
async fn a_model_that_keeps_failing_the_schema_answers_through_the_final_output_tool() {
    // Arrange
    let case = case_named(case::FINAL_OUTPUT_CASE);
    let invalid = || completion("stop", json!({"content": r#"{"answer": 42}"#}));
    let through_the_tool = call("final_output", &json!({"answer": "final-ok"}));

    // Act
    let played = play(
        &case,
        LOCAL,
        &local_environment(),
        vec![invalid(), invalid(), invalid(), through_the_tool],
    )
    .await;

    // Assert
    assert!(
        played.carries(
            0,
            &router_template("tool_aware_structured_output_instruction.txt")
        ),
        "{:?}",
        played.answer
    );
    assert!(!played.bodies[0].to_string().contains("final_output"));
    let last = played.bodies.len() - 1;
    assert!(played.carries(last, &router_template("output_tool_instruction.txt")));
    assert!(played.carries(last, &router_template("output_tool_description.txt")));
    assert!(case.grade(played.response()).passed());
    assert_eq!(case.grade("42").missing.len(), 1);
}

#[tokio::test]
async fn a_json_object_model_gets_the_object_instruction_and_a_reasoning_placeholder() {
    // Arrange
    let case = case_named(case::JSON_OBJECT_CASE);
    let environment = [
        ("DEEPSEEK_API_KEY", "test-key".to_string()),
        ("DEEPSEEK_BASE_URL", "{server}".to_string()),
    ];

    // Act
    let played = play(
        &case,
        DEEPSEEK,
        &environment,
        vec![
            call("read", &read_readme()),
            answer("The project is Lantern."),
        ],
    )
    .await;

    // Assert
    assert!(
        played.carries(0, &router_template("structured_output_instruction.txt")),
        "{:?}",
        played.answer
    );
    assert!(played.carries(1, &router_template("missing_reasoning_note.txt")));
    assert!(case.grade(played.response()).passed());
}

/// A Messages reply that ends with the text `text`.
fn messages_text(text: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "msg-1",
        "type": "message",
        "role": "assistant",
        "model": "claude-sonnet-5-5",
        "content": [{"type": "text", "text": text}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 30, "output_tokens": 7}
    }))
}

#[tokio::test]
async fn a_prompted_model_is_asked_for_one_json_object_in_its_system_text() {
    // Arrange
    let case = case_named(case::PROMPTED_ANSWER_CASE);
    let environment = [
        ("ANTHROPIC_API_KEY", "test-key".to_string()),
        ("ANTHROPIC_BASE_URL", "{server}/v1".to_string()),
    ];

    // Act
    let played = play(
        &case,
        SONNET,
        &environment,
        vec![messages_text(&json!({"answer": "prompt-ok"}).to_string())],
    )
    .await;

    // Assert
    assert!(
        played.carries(
            0,
            &router_template("anthropic_prompted_output_instruction.txt")
        ),
        "{:?} {:?}",
        played.answer,
        played.bodies
    );
    assert!(case.grade(played.response()).passed());
}

#[tokio::test]
async fn an_anthropic_model_answers_through_the_output_tool() {
    // Arrange
    let case = case_named(case::FINAL_OUTPUT_CASE);
    let setup = Setup {
        output_mode: Some(StructuredOutputMode::ForcedTool),
        ..Setup::default()
    };
    let environment = [
        ("ANTHROPIC_API_KEY", "test-key".to_string()),
        ("ANTHROPIC_BASE_URL", "{server}/v1".to_string()),
    ];
    let through_the_tool = ResponseTemplate::new(200).set_body_json(json!({
        "id": "msg-1",
        "type": "message",
        "role": "assistant",
        "model": "claude-sonnet-5-5",
        "content": [{
            "type": "tool_use",
            "id": "tool-1",
            "name": "structured_output",
            "input": {"answer": "final-ok"}
        }],
        "stop_reason": "tool_use",
        "usage": {"input_tokens": 30, "output_tokens": 7}
    }));

    // Act
    let played = play_with(setup, &case, SONNET, &environment, vec![through_the_tool]).await;

    // Assert
    assert!(
        played.carries(0, &router_template("anthropic_output_tool_description.txt")),
        "{:?} {:?}",
        played.answer,
        played.bodies
    );
    assert!(case.grade(played.response()).passed());
}
