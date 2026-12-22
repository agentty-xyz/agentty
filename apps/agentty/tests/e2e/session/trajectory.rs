//! The trajectory page of an `ag-harness` session: its settled turns as a
//! collapsible tree beside an inspector, read from the session's durable
//! harness history.

use std::time::Duration;

use serde_json::json;
use testty::assertion::{self, MatchResult};
use testty::frame::TerminalFrame;
use testty::proof::report::ProofReport;
use testty::region::Region;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::fixture::E2eResult;
use super::harness::{NO_LOCAL_SERVER, answer, switch_to_harness_muse_model};
use crate::common;
use crate::common::FeatureTest;

/// Narration the scripted model writes beside its tool call.
const NARRATION: &str = "I will write the notes file first.";
/// Reasoning the scripted model returns with its tool call.
const REASONING: &str = "The user wants a notes file; write it, then confirm.";
/// Answer the scripted provider returns after the write succeeds.
const NOTES_ANSWER: &str = "Created notes.txt with the word harness.";
/// Answer the scripted provider returns to the follow-up turn.
const SUMMARY_ANSWER: &str = "The notes file holds one line: harness.";
/// Inspector fact of a turn with a request that reported no usage, which
/// leaves its reasoning count unknown, as the padded label column writes it.
const UNKNOWN_REASONING_FACT: &str = "Reasoning tokens  —";
/// Inspector fact of a turn whose provider reported zero reasoning tokens.
const ZERO_REASONING_FACT: &str = "Reasoning tokens  0";

/// Scripts a provider that reasons, narrates, and writes `notes.txt` before
/// answering, then answers a follow-up turn. The tool-call response reports
/// no usage, so the first turn's token counts are lower bounds. The
/// commit-message utility, whose prompt repeats the session requests, gets
/// its own answer.
async fn trajectory_provider() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains(
            "Generate the canonical session commit message",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {"content": json!({"answer": "Add notes"}).to_string()}
            }]
        })))
        .with_priority(1)
        .mount(&server)
        .await;
    // Unlike the first turn's requests, this answer reports its reasoning
    // count, so the inspector shows a reported zero beside an unknown count.
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains("Summarize the notes"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {
                    "content": json!({"answer": SUMMARY_ANSWER, "questions": []}).to_string()
                }
            }],
            "usage": {
                "prompt_tokens": 30,
                "completion_tokens": 7,
                "total_tokens": 37,
                "completion_tokens_details": {"reasoning_tokens": 0}
            }
        })))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains(r#""tool_call_id":"call-write""#))
        .respond_with(answer(NOTES_ANSWER))
        .with_priority(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains("Create notes"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "content": NARRATION,
                    "reasoning_content": REASONING,
                    "tool_calls": [{
                        "id": "call-write",
                        "type": "function",
                        "function": {
                            "name": "write",
                            "arguments": json!({
                                "path": "notes.txt",
                                "patch": "--- /dev/null\n+++ b/notes.txt\n@@ -0,0 +1 @@\n+harness\n"
                            }).to_string()
                        }
                    }]
                }
            }]
        })))
        .with_priority(3)
        .mount(&server)
        .await;

    server
}

/// Matches `text` anywhere on screen, for waits on model turns.
fn wait_for_turn(
    text: &'static str,
) -> impl Fn(&TerminalFrame) -> MatchResult + Send + Sync + 'static {
    move |frame| {
        let full = Region::full(frame.cols(), frame.rows());

        assertion::match_text_in_region(frame, text, &full)
    }
}

#[tokio::test]
async fn test_trajectory_inspector() -> E2eResult {
    // Arrange
    let server = trajectory_provider().await;

    // Act, Assert
    FeatureTest::new("trajectory_inspector")
        .with_git()
        .with_terminal_size(140, 36)
        .env("OPENAI_COMPATIBLE_BASE_URL", NO_LOCAL_SERVER)
        .env("MODEL_API_KEY", "test-key")
        .env("MODEL_API_BASE_URL", server.uri())
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("a")
                    .wait_for_text("Start immediately", 5000)
                    .press_key("Enter")
                    .step(common::wait_for_prompt_composer())
                    .compose(&switch_to_harness_muse_model())
                    .write_text("Create notes")
                    .wait_for_text("Create notes", 3000)
                    .press_key("Enter")
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        wait_for_turn(NOTES_ANSWER),
                    )
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        wait_for_turn("[Commit] committed"),
                    )
                    .press_key("Enter")
                    .step(common::wait_for_prompt_composer())
                    .write_text("Summarize the notes")
                    .wait_for_text("Summarize the notes", 3000)
                    .press_key("Enter")
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        wait_for_turn(SUMMARY_ANSWER),
                    )
                    // Open the page: the newest turn shows expanded.
                    .write_text("T")
                    .wait_for_text("Trajectory", 5000)
                    .wait_for_text("2 turns", 5000)
                    // Expand every turn and inspect the first turn, whose
                    // tool-call request reported no usage.
                    .write_text("L")
                    .press_key("g")
                    .step(common::wait_for_frame_text(&[UNKNOWN_REASONING_FACT], &[]))
                    .wait_for_stable_frame(300, 3000)
                    .capture_labeled(
                        "partly_unreported_usage",
                        "Turn 1 usage, one request unreported",
                    )
                    // Select the first turn's assistant message.
                    .press_key("j")
                    .press_key("j")
                    .press_key("j")
                    .wait_for_text("Assistant message · turn 1", 3000)
                    .wait_for_stable_frame(300, 3000)
                    .capture_labeled("assistant_message", "Turn 1 expanded, message inspected")
                    // Select the tool result and focus the inspector.
                    .press_key("j")
                    .press_key("j")
                    .wait_for_text("Tool result · write", 3000)
                    .press_key("Tab")
                    .wait_for_stable_frame(300, 3000)
                    .capture_labeled("tool_result", "Tool result inspected with focus")
                    // Back to the tree, everything collapsed.
                    .press_key("Esc")
                    .wait_for_text("h/l: fold", 3000)
                    .write_text("H")
                    .step(common::wait_for_frame_text(&["Turn 2"], &["TOOL CALL"]))
                    .capture_labeled("collapsed_overview", "Every turn collapsed")
                    // Inspect the second turn, which reported zero reasoning.
                    .write_text("G")
                    .step(common::wait_for_frame_text(
                        &[ZERO_REASONING_FACT],
                        &[UNKNOWN_REASONING_FACT],
                    ))
                    .wait_for_stable_frame(300, 3000)
                    .capture_labeled("zero_reasoning", "Turn 2 usage, reasoning reported as zero")
                    // Filter the tree to nodes mentioning the notes file.
                    .press_key("/")
                    .write_text("notes.txt")
                    .press_key("Enter")
                    .wait_for_text("matching rows", 3000)
                    .wait_for_stable_frame(300, 3000)
                    .capture_labeled("search_filter", "Tree filtered by notes.txt")
            },
            |frame, report| {
                Box::pin(async move {
                    assert_trajectory_captures(report);
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "/ notes.txt", &full);
                    assertion::assert_text_in_region(frame, "TOOL CALL", &full);
                })
            },
        )
        .await?;

    Ok(())
}

/// Asserts each captured page state shows the rows and inspector content it
/// documents.
fn assert_trajectory_captures(report: &ProofReport) {
    let text = |index: usize| common::frame_from_capture(&report.captures[index]).all_text();
    let partial = text(0);
    assert_eq!(fact(&partial, "Input tokens"), Some("≥30"), "{partial}");
    assert_eq!(fact(&partial, "Output tokens"), Some("≥7"), "{partial}");
    assert_eq!(fact(&partial, "Reasoning tokens"), Some("—"), "{partial}");
    let message = text(1);
    for expected in [
        "Turn 1",
        "Turn 2",
        "CONTEXT",
        "USER",
        "Create notes",
        "ASSISTANT",
        "TOOL CALL",
        "write notes.txt",
        "RESULT",
        "ANSWER",
        NARRATION,
    ] {
        assert!(message.contains(expected), "{expected} in:\n{message}");
    }
    let result = text(2);
    assert!(result.contains("Tool result · write"), "{result}");
    assert!(result.contains("Status"), "{result}");
    let overview = text(3);
    assert!(!overview.contains("TOOL CALL"), "{overview}");
    assert!(overview.contains("Turn 2"), "{overview}");
    let zero = text(4);
    assert_eq!(fact(&zero, "Input tokens"), Some("30"), "{zero}");
    assert_eq!(fact(&zero, "Reasoning tokens"), Some("0"), "{zero}");
}

/// Returns the value the inspector shows beside `label` in `screen`, or
/// `None` without that fact.
fn fact<'screen>(screen: &'screen str, label: &str) -> Option<&'screen str> {
    let (_, after) = screen.split_once(label)?;

    after.split_whitespace().next()
}
