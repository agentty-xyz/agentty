//! Mid-turn steering through the CLI channel's `stream-json` stdin.

use std::sync::Arc;
use std::time::Duration;

use ag_contracts::{
    AgentChannel as _, AgentError, AgentRequestKind, ModelUsage, TurnEvent, TurnRequest, TurnResult,
};
use ag_protocol::{
    AgentResponse, GraphDirectiveItem, ProtocolRequestProfile, QuestionItem, TurnPrompt,
    TurnPromptAttachment, TurnPromptTextSource,
};
use ag_session::AgentKind;
use serde_json::json;
use tempfile::tempdir;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::support::make_turn_request;
use crate::agent::usage::Billing;
use crate::agent::{MockAgentBackend, ParsedResponse};
use crate::channel::cli::{CliAgentChannel, append_follow_up_response, kept_turn_contents};

/// Claude stand-in that answers with the second stdin message it reads,
/// then waits for stdin to close before exiting.
fn steerable_claude_command() -> std::process::Command {
    let mut command = std::process::Command::new("sh");
    command.arg("-c").arg(
        "IFS= read -r initial; IFS= read -r steer; case \"$steer\" in *'focus on the parser'*) \
         answer='steered' ;; *) answer='not steered' ;; esac; printf \
         '{\"type\":\"result\",\"result\":\"{\\\\\"answer\\\\\":\\\\\"%s\\\\\",\\\\\"questions\\\\\
         \":[]}\"}\\n' \"$answer\"; cat >/dev/null",
    );

    command
}

/// Claude stand-in that reads the steering prompt only after its first turn
/// ended, so it answers the prompt in a follow-up turn of the same run.
fn late_steered_claude_command() -> std::process::Command {
    let mut command = std::process::Command::new("sh");
    command.arg("-c").arg(
        "IFS= read -r initial; IFS= read -r steer; printf '%s\\n' \
         '{\"type\":\"result\",\"result\":\"{\\\"answer\\\":\\\"first\\\",\\\"questions\\\":[]}\",\
         \"usage\":{\"input_tokens\":11,\"output_tokens\":7}}' \
         '{\"type\":\"result\",\"result\":\"{\\\"answer\\\":\\\"second\\\",\\\"questions\\\":[]}\"\
         ,\"usage\":{\"input_tokens\":5,\"output_tokens\":3}}'; cat >/dev/null",
    );

    command
}

/// Claude stand-in whose follow-up turn answers a steer in plain text.
fn malformed_follow_up_claude_command() -> std::process::Command {
    let mut command = std::process::Command::new("sh");
    command.arg("-c").arg(
        "IFS= read -r initial; IFS= read -r steer; printf '%s\\n' \
         '{\"type\":\"result\",\"result\":\"{\\\"answer\\\":\\\"first\\\",\\\"questions\\\":[]}\"\
         }' '{\"type\":\"result\",\"result\":\"plain follow-up\"}'; cat >/dev/null",
    );

    command
}

/// Claude stand-in for a protocol-repair turn that still answers in plain
/// text.
fn failed_repair_claude_command() -> std::process::Command {
    let mut command = std::process::Command::new("sh");
    command
        .arg("-c")
        .arg("cat >/dev/null; printf '%s\\n' '{\"type\":\"result\",\"result\":\"still plain\"}'");

    command
}

/// Claude stand-in for a utility turn that reads stdin to its end.
fn utility_claude_command() -> std::process::Command {
    let mut command = std::process::Command::new("sh");
    command
        .arg("-c")
        .arg("cat >/dev/null; printf '%s' '{\"answer\":\"done\"}'");

    command
}

/// Builds a Claude CLI channel whose every turn runs `command`.
fn claude_channel(command: fn() -> std::process::Command) -> CliAgentChannel {
    let mut backend = MockAgentBackend::new();
    backend
        .expect_build_command()
        .returning(move |_| Ok(command()));

    CliAgentChannel::with_backend(Arc::new(backend), AgentKind::Claude)
}

/// Starts one turn on `channel` and waits until its process is running.
async fn start_turn(
    channel: &CliAgentChannel,
    request: TurnRequest,
) -> JoinHandle<Result<TurnResult, AgentError>> {
    let (events_tx, mut events_rx) = mpsc::unbounded_channel();
    let turn = tokio::spawn(channel.run_turn("session".into(), request, events_tx));
    tokio::time::timeout(Duration::from_secs(10), async {
        while !matches!(
            events_rx.recv().await,
            Some(TurnEvent::PidUpdate(Some(_))) | None
        ) {}
    })
    .await
    .expect("turn process starts");

    turn
}

/// Awaits one spawned turn with a deadline that proves stdin was closed.
async fn finish_turn(turn: JoinHandle<Result<TurnResult, AgentError>>) -> TurnResult {
    tokio::time::timeout(Duration::from_secs(10), turn)
        .await
        .expect("stdin closes once the turn reports its result")
        .expect("turn task")
        .expect("turn")
}

#[tokio::test]
async fn claude_session_turn_reads_steering_prompt_and_closes_stdin_after_result() {
    // Arrange
    let directory = tempdir().expect("temporary folder");
    let channel = claude_channel(steerable_claude_command);
    let turn = start_turn(&channel, make_turn_request(directory.path().to_path_buf())).await;

    // Act
    let steered = channel
        .steer_turn("session".into(), "focus on the parser".into())
        .await;
    let result = finish_turn(turn).await;
    let after_turn = channel
        .steer_turn("session".into(), "too late".into())
        .await;

    // Assert
    assert!(steered.is_ok());
    assert_eq!(result.assistant_message.to_display_text(), "steered");
    assert!(matches!(after_turn, Err(AgentError::Runtime(_))));
}

#[tokio::test]
async fn claude_session_turn_keeps_every_answer_when_a_steer_gets_a_follow_up_turn() {
    // Arrange
    let directory = tempdir().expect("temporary folder");
    let channel = claude_channel(late_steered_claude_command);
    let turn = start_turn(&channel, make_turn_request(directory.path().to_path_buf())).await;

    // Act
    let steered = channel
        .steer_turn("session".into(), "focus on the parser".into())
        .await;
    let result = finish_turn(turn).await;

    // Assert
    assert!(steered.is_ok());
    assert_eq!(
        result.assistant_message.to_display_text(),
        "first\n\nsecond"
    );
    assert_eq!(result.usage.input_tokens(), 16);
    assert_eq!(result.usage.output_tokens(), 10);
}

#[tokio::test]
async fn claude_session_turn_keeps_primary_answer_when_a_follow_up_reply_is_malformed() {
    // Arrange
    let directory = tempdir().expect("temporary folder");
    let mut backend = MockAgentBackend::new();
    let mut sequence = mockall::Sequence::new();
    backend
        .expect_build_command()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_| Ok(malformed_follow_up_claude_command()));
    backend
        .expect_build_command()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_| Ok(failed_repair_claude_command()));
    let channel = CliAgentChannel::with_backend(Arc::new(backend), AgentKind::Claude);
    let turn = start_turn(&channel, make_turn_request(directory.path().to_path_buf())).await;

    // Act
    let steered = channel
        .steer_turn("session".into(), "focus on the parser".into())
        .await;
    let result = finish_turn(turn).await;

    // Assert
    assert!(steered.is_ok());
    assert_eq!(
        result.assistant_message.to_display_text(),
        "first\n\nplain follow-up"
    );
    let usage = &result.usage.models[0];
    assert_eq!(
        (usage.requests, usage.unreported_requests),
        (2, 2),
        "the follow-up repair process is charged to the turn"
    );
}

/// Builds one Claude `result` line answering `answer` and asking
/// `questions`, with usage of `input_tokens` in and one token out.
fn result_line(answer: &str, questions: &serde_json::Value, input_tokens: u64) -> String {
    json!({
        "type": "result",
        "result": json!({"answer": answer, "questions": questions}).to_string(),
        "usage": {"input_tokens": input_tokens, "output_tokens": 1},
    })
    .to_string()
}

/// How Claude Code marks one result.
#[derive(Clone, Copy)]
enum ResultMark {
    /// A turn that answers a message Agentty sent.
    Answer,
    /// A turn a background task's notification started.
    Notification,
    /// A notification's turn that picked up a message Agentty sent.
    NotificationAnswer,
    /// No mark, as from a Claude Code that reports none.
    Unmarked,
}

/// Builds one Claude `result` line answering `answer` with one token in
/// and out, marked as `mark` describes.
fn marked_result_line(answer: &str, mark: ResultMark) -> String {
    let mut line = json!({
        "type": "result",
        "result": json!({"answer": answer, "questions": []}).to_string(),
        "usage": {"input_tokens": 1, "output_tokens": 1},
    });
    if matches!(
        mark,
        ResultMark::Notification | ResultMark::NotificationAnswer
    ) {
        line["origin"] = json!({"kind": "task-notification"});
    }
    if matches!(mark, ResultMark::Answer | ResultMark::NotificationAnswer) {
        line["user_message_uuid"] = json!("7b0c1f0e-2f4b-4c56-9f55-1f4f6f3f8a01");
    }

    line.to_string()
}

/// Returns a command that reads `stdin_reads` stdin messages, prints
/// `lines`, and waits for stdin to close.
fn printing_command(stdin_reads: usize, lines: &[String]) -> std::process::Command {
    let mut command = std::process::Command::new("sh");
    command
        .arg("-c")
        .arg(format!(
            "{}printf '%s\\n' \"$@\"; cat >/dev/null",
            "IFS= read -r message; ".repeat(stdin_reads)
        ))
        .arg("sh")
        .args(lines);

    command
}

/// Builds a channel for `kind` whose every turn runs [`printing_command`].
fn printing_channel(kind: AgentKind, stdin_reads: usize, lines: Vec<String>) -> CliAgentChannel {
    let mut backend = MockAgentBackend::new();
    backend
        .expect_build_command()
        .returning(move |_| Ok(printing_command(stdin_reads, &lines)));

    CliAgentChannel::with_backend(Arc::new(backend), kind)
}

#[tokio::test]
async fn claude_session_turn_keeps_only_the_last_result_when_nothing_was_steered() {
    // Arrange
    let directory = tempdir().expect("temporary folder");
    let asked = json!([{"text": "Which parser?", "options": ["Strict"]}]);
    let channel = printing_channel(
        AgentKind::Claude,
        0,
        vec![
            result_line("first", &asked, 11),
            result_line("second", &asked, 5),
            result_line("third", &asked, 3),
        ],
    );
    let turn = start_turn(&channel, make_turn_request(directory.path().to_path_buf())).await;

    // Act
    let result = finish_turn(turn).await;

    // Assert
    assert_eq!(result.assistant_message.answer, "third");
    assert_eq!(
        result.assistant_message.questions,
        [QuestionItem::with_options(
            "Which parser?",
            vec!["Strict".to_string()]
        )]
    );
    assert_eq!(
        (result.usage.input_tokens(), result.usage.output_tokens()),
        (19, 3),
        "every result's usage counts once, dropped results included"
    );
}

#[tokio::test]
async fn claude_session_turn_keeps_a_valid_answer_over_later_prose_without_a_repair() {
    // Arrange
    let directory = tempdir().expect("temporary folder");
    let lines = vec![
        result_line("first", &json!([]), 11),
        json!({"type": "result", "result": "plain prose"}).to_string(),
    ];
    let mut backend = MockAgentBackend::new();
    backend
        .expect_build_command()
        .times(1)
        .returning(move |_| Ok(printing_command(0, &lines)));
    let channel = CliAgentChannel::with_backend(Arc::new(backend), AgentKind::Claude);
    let turn = start_turn(&channel, make_turn_request(directory.path().to_path_buf())).await;

    // Act
    let result = finish_turn(turn).await;

    // Assert
    assert_eq!(result.assistant_message.answer, "first");
}

/// One run: its name, whether a prompt is steered in, the answers and
/// marks of its results, and the answer the turn keeps.
type MarkedRun = (
    &'static str,
    bool,
    &'static [(&'static str, ResultMark)],
    &'static str,
);

#[tokio::test]
async fn claude_session_turn_drops_only_results_that_answer_no_message() {
    // Arrange
    let cases: [MarkedRun; 7] = [
        (
            "no steer, then a notification",
            false,
            &[
                ("first", ResultMark::Answer),
                ("extra", ResultMark::Notification),
            ],
            "first",
        ),
        (
            "steer absorbed mid-turn, then a notification",
            true,
            &[
                ("first", ResultMark::Answer),
                ("extra", ResultMark::Notification),
            ],
            "first",
        ),
        (
            "steer reply, then a notification",
            true,
            &[
                ("first", ResultMark::Answer),
                ("second", ResultMark::Answer),
                ("extra", ResultMark::Notification),
            ],
            "first\n\nsecond",
        ),
        (
            "notification, then a steer reply",
            true,
            &[
                ("first", ResultMark::Answer),
                ("extra", ResultMark::Notification),
                ("second", ResultMark::Answer),
            ],
            "first\n\nsecond",
        ),
        (
            "notification turn that picked up the steer",
            true,
            &[
                ("first", ResultMark::Answer),
                ("second", ResultMark::NotificationAnswer),
            ],
            "first\n\nsecond",
        ),
        (
            "unmarked results after a steer",
            true,
            &[
                ("first", ResultMark::Unmarked),
                ("second", ResultMark::Unmarked),
                ("third", ResultMark::Unmarked),
            ],
            "first\n\nsecond\n\nthird",
        ),
        (
            "notification marks without message ids",
            true,
            &[
                ("first", ResultMark::Unmarked),
                ("second", ResultMark::Notification),
            ],
            "first\n\nsecond",
        ),
    ];

    for (name, steers, results, expected_answer) in cases {
        let directory = tempdir().expect("temporary folder");
        let lines = results
            .iter()
            .map(|(answer, mark)| marked_result_line(answer, *mark))
            .collect::<Vec<_>>();
        let result_count = u64::try_from(lines.len()).expect("result count");
        let channel = printing_channel(AgentKind::Claude, 1 + usize::from(steers), lines);
        let turn = start_turn(&channel, make_turn_request(directory.path().to_path_buf())).await;

        // Act
        if steers {
            channel
                .steer_turn("session".into(), "focus on the parser".into())
                .await
                .expect("steer is delivered");
        }
        let result = finish_turn(turn).await;

        // Assert
        assert_eq!(result.assistant_message.answer, expected_answer, "{name}");
        assert_eq!(
            (result.usage.input_tokens(), result.usage.output_tokens()),
            (result_count, result_count),
            "{name}: every result's usage counts once"
        );
    }
}

#[tokio::test]
async fn claude_session_turn_asks_each_question_once_across_steered_answers() {
    // Arrange
    let directory = tempdir().expect("temporary folder");
    let channel = printing_channel(
        AgentKind::Claude,
        2,
        vec![
            result_line("first", &json!([{"text": "Which schema?"}]), 11),
            result_line(
                "second",
                &json!([
                    {"text": "Which parser?", "options": ["Strict", "Lenient"]},
                    {"text": "Which schema?"},
                ]),
                5,
            ),
            result_line(
                "third",
                &json!([
                    {"text": "Which schema?"},
                    {"text": " Which parser?\n", "options": ["Strict ", " Lenient"]},
                    {"text": "Which parser?", "options": ["Strict"]},
                ]),
                3,
            ),
        ],
    );
    let turn = start_turn(&channel, make_turn_request(directory.path().to_path_buf())).await;

    // Act
    let steered = channel
        .steer_turn("session".into(), "focus on the parser".into())
        .await;
    let result = finish_turn(turn).await;

    // Assert
    assert!(steered.is_ok());
    assert_eq!(result.assistant_message.answer, "first\n\nsecond\n\nthird");
    assert_eq!(
        result.assistant_message.questions,
        [
            QuestionItem::new("Which schema?"),
            QuestionItem::with_options(
                "Which parser?",
                vec!["Strict".to_string(), "Lenient".to_string()]
            ),
            QuestionItem::with_options("Which parser?", vec!["Strict".to_string()]),
        ]
    );
    assert_eq!(
        (result.usage.input_tokens(), result.usage.output_tokens()),
        (19, 3)
    );
}

#[tokio::test]
async fn other_cli_backends_keep_their_last_message_and_sum_their_usage() {
    // Arrange
    let answer = |answer: &str| json!({"answer": answer, "questions": []}).to_string();
    let codex_lines = ["first", "second"]
        .into_iter()
        .flat_map(|text| {
            [
                json!({
                    "type": "item.completed",
                    "item": {"type": "agent_message", "text": answer(text)},
                })
                .to_string(),
                json!({
                    "type": "turn.completed",
                    "usage": {"input_tokens": 7, "output_tokens": 2},
                })
                .to_string(),
            ]
        })
        .collect::<Vec<_>>();
    let antigravity_lines = ["first", "second"]
        .into_iter()
        .map(|text| json!({"response": answer(text)}).to_string())
        .collect::<Vec<_>>();
    let cases = [
        (AgentKind::Codex, codex_lines, Some((14, 4))),
        (AgentKind::Antigravity, antigravity_lines, None),
    ];

    for (kind, lines, expected_usage) in cases {
        let directory = tempdir().expect("temporary folder");
        let channel = printing_channel(kind, 0, lines);
        let turn = start_turn(&channel, make_turn_request(directory.path().to_path_buf())).await;

        // Act
        let result = finish_turn(turn).await;

        // Assert
        assert_eq!(result.assistant_message.answer, "second", "{kind}");
        if let Some(expected_usage) = expected_usage {
            assert_eq!(
                (result.usage.input_tokens(), result.usage.output_tokens()),
                expected_usage,
                "{kind}"
            );
        }
    }
}

#[test]
fn kept_turn_contents_are_every_steered_result_or_the_newest_valid_one() {
    // Arrange
    let first = json!({"answer": "first", "questions": []}).to_string();
    let second = json!({"answer": "second", "questions": []}).to_string();
    let (first, second) = (first.as_str(), second.as_str());
    let cases: [(&[&str], usize, &[&str]); 8] = [
        (&[first], 0, &[first]),
        (&["prose"], 0, &["prose"]),
        (&[first, second], 0, &[second]),
        (&[first, "prose"], 0, &[first]),
        (&["prose", first, "more prose"], 0, &[first]),
        (&["prose", "more prose"], 0, &["more prose"]),
        (&[first, "prose"], 1, &[first, "prose"]),
        (&[first, second, "prose"], 2, &[first, second, "prose"]),
    ];

    for (contents, delivered_steers, expected) in cases {
        let parsed = ParsedResponse {
            billing: Billing::Metered,
            content: contents[0].to_string(),
            follow_up_contents: contents[1..].iter().map(ToString::to_string).collect(),
            totals: None,
            usage: ModelUsage::unreported("", 1),
        };

        // Act
        let kept = kept_turn_contents(
            AgentKind::Claude,
            &parsed,
            delivered_steers,
            ProtocolRequestProfile::SessionTurn,
        );

        // Assert
        assert_eq!(kept, expected);
    }
}

#[test]
fn follow_up_response_joins_only_nonempty_answers_and_keeps_questions() {
    // Arrange
    let cases = [
        ("", "second", vec![], "second"),
        (
            "first",
            "",
            vec![QuestionItem::new("Which parser?")],
            "first",
        ),
        ("first", " \n", vec![], "first"),
    ];

    for (primary_answer, follow_up_answer, follow_up_questions, expected_answer) in cases {
        let mut response = AgentResponse::plain(primary_answer);
        response.notes = vec!["First note.".to_string()];
        let first = GraphDirectiveItem::from_value(json!("first"));
        let second = GraphDirectiveItem::from_value(json!("the second"));
        response.graph_directives = vec![first.clone()];
        let mut follow_up = AgentResponse::plain(follow_up_answer);
        follow_up.questions.clone_from(&follow_up_questions);
        follow_up.notes = vec!["Follow-up note.".to_string()];
        follow_up.graph_directives = vec![second.clone()];

        // Act
        append_follow_up_response(&mut response, follow_up);

        // Assert
        assert_eq!(response.answer, expected_answer);
        assert_eq!(response.questions, follow_up_questions);
        assert_eq!(response.notes, ["First note.", "Follow-up note."]);
        assert_eq!(response.graph_directives, [first, second]);
    }
}

#[tokio::test]
async fn claude_utility_turn_rejects_steering() {
    // Arrange
    let directory = tempdir().expect("temporary folder");
    let channel = claude_channel(utility_claude_command);
    let mut request = make_turn_request(directory.path().to_path_buf());
    request.request_kind = AgentRequestKind::UtilityPrompt;
    let turn = start_turn(&channel, request).await;

    // Act
    let steered = channel
        .steer_turn("session".into(), "focus on the parser".into())
        .await;
    let result = finish_turn(turn).await;

    // Assert
    assert!(matches!(steered, Err(AgentError::Runtime(_))));
    assert_eq!(result.assistant_message.to_display_text(), "done");
}

#[tokio::test]
async fn claude_session_turn_keeps_image_prompts_for_a_later_turn() {
    // Arrange
    let directory = tempdir().expect("temporary folder");
    let channel = claude_channel(steerable_claude_command);
    let turn = start_turn(&channel, make_turn_request(directory.path().to_path_buf())).await;
    let image_prompt = TurnPrompt {
        attachments: vec![TurnPromptAttachment {
            placeholder: "[Image #1]".to_string(),
            local_image_path: directory.path().join("image.png"),
        }],
        text: "Check [Image #1]".to_string(),
        text_source: TurnPromptTextSource::UserPrompt,
    };

    // Act
    let image_steered = channel.steer_turn("session".into(), image_prompt).await;
    let text_steered = channel
        .steer_turn("session".into(), "focus on the parser".into())
        .await;
    let result = finish_turn(turn).await;

    // Assert
    assert_eq!(
        image_steered
            .expect_err("image prompt stays queued")
            .to_string(),
        "Claude cannot receive images during a turn"
    );
    assert!(text_steered.is_ok());
    assert_eq!(result.assistant_message.to_display_text(), "steered");
}
