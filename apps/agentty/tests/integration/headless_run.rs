//! `agentty run`: one session run without the terminal UI, on the native
//! harness against a scripted provider or on a scripted agent CLI, its
//! streamed transcript, exit codes, and JSON summary.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Output;

use assert_cmd::cargo::cargo_bin;
use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Harness provider variables every run starts with, as the PTY scenarios
/// set them: keys and endpoints blank, and the local model server on a port
/// nothing listens on, so a host's own keys and Ollama never join a run.
const PROVIDER_ENV: [(&str, &str); 26] = [
    ("ANTHROPIC_API_KEY", ""),
    ("ANTHROPIC_BASE_URL", ""),
    ("DASHSCOPE_API_KEY", ""),
    ("DASHSCOPE_BASE_URL", ""),
    ("DEEPSEEK_API_KEY", ""),
    ("DEEPSEEK_BASE_URL", ""),
    ("GEMINI_API_KEY", ""),
    ("GEMINI_BASE_URL", ""),
    ("KIMI_API_KEY", ""),
    ("KIMI_BASE_URL", ""),
    ("MINIMAX_API_KEY", ""),
    ("MINIMAX_BASE_URL", ""),
    ("MODEL_API_BASE_URL", ""),
    ("MODEL_API_KEY", ""),
    ("OPENAI_API_KEY", ""),
    ("OPENAI_BASE_URL", ""),
    ("OPENAI_COMPATIBLE_API_KEY", ""),
    ("OPENAI_COMPATIBLE_BASE_URL", "http://127.0.0.1:9/v1"),
    ("OPENAI_COMPATIBLE_CONTEXT_WINDOW", ""),
    ("OPENAI_COMPATIBLE_MAX_OUTPUT_TOKENS", ""),
    ("OPENAI_COMPATIBLE_MODEL", ""),
    ("OPENAI_COMPATIBLE_REPORTED_COST", ""),
    ("TOKENHUB_API_KEY", ""),
    ("TOKENHUB_BASE_URL", ""),
    ("ZAI_API_KEY", ""),
    ("ZAI_BASE_URL", ""),
];

/// Model every run selects, served by the scripted Muse provider.
const MODEL: &str = "muse-spark-1.3";
/// Answer of the first turn, after its tool calls.
const FIRST_ANSWER: &str = "Created notes.txt.";
/// Answer of the follow-up turn.
const FOLLOW_UP_ANSWER: &str = "The notes say harness.";
/// Question the design prompt asks.
const QUESTION: &str = "Which approach?";
/// Answer to the question's first option.
const CHOSEN_ANSWER: &str = "Going with Option Alpha.";
/// Project impact the focused review of a session's changes reports.
const REVIEW_IMPACT: &str = "Adds a notes file.";

/// Model runs on the Claude Code CLI select.
const CLAUDE_MODEL: &str = "claude-sonnet-5-5";
/// What the scripted Claude Code CLI prints when a turn fails.
const CLAUDE_FAILURE: &str = "claude stub refused the turn";
/// A Claude Code CLI that reads one `stream-json` user message and answers
/// it with one `result`, using only shell builtins: it titles the session,
/// names its commits, reviews its changes without suggestions, writes
/// `notes.txt` for `Create notes`, asks [`QUESTION`] for `Pick an approach`
/// and answers [`CHOSEN_ANSWER`] to its first option, changes a file without
/// answer text for `Stay silent`, does nothing for `Do nothing`, fails for
/// `Break the turn`, and gives every other message a plain answer.
/// Each result reports the same usage.
const CLAUDE_STUB: &str = r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  printf '2.1.300 (Claude Code)\n'
  exit 0
fi
IFS= read -r request
case "$request" in
  *"Generate a concise, commit-style title"* | *"Generate the canonical session commit message"*)
    output='{"answer":"Add notes"}' ;;
  *"Review the Git diff for display in a terminal UI."*)
    output='{"candidate_decisions":[],"project_impact":["Adds a notes file."],"suggestions":[]}' ;;
  *"Summarize the notes"*)
    output='{"answer":"The notes say harness.","questions":[]}' ;;
  *"Option Alpha"*)
    output='{"answer":"Going with Option Alpha.","questions":[]}' ;;
  *"Stay silent"*)
    printf 'quiet\n' > notes.txt
    output='{"answer":"","questions":[]}' ;;
  *"Do nothing"*)
    output='{"answer":"","questions":[]}' ;;
  *"Break the turn"*)
    printf 'claude stub refused the turn\n' >&2
    exit 1 ;;
  *"Create notes"*)
    printf 'harness\n' > notes.txt
    output='{"answer":"Created notes.txt.","questions":[]}' ;;
  *"Pick an approach"*)
    output='{"answer":"There are two ways.","questions":[{"options":["Option Alpha","Option Beta"],"text":"Which approach?"}]}' ;;
  *)
    output='{"answer":"Done.","questions":[]}' ;;
esac
printf '{"type":"result","subtype":"success","structured_output":%s,"usage":{"input_tokens":20,"output_tokens":5,"cache_read_input_tokens":7,"cache_creation_input_tokens":3}}\n' "$output"
"#;

/// An isolated Agentty root, home, and Git project for one run, with only
/// Git on `PATH` unless [`Fixture::with_claude`] adds a scripted Claude Code
/// CLI: without agent CLIs, the focused review runs on the
/// session's harness model rather than a CLI installed on the host.
struct Fixture {
    agentty_root: PathBuf,
    bin: PathBuf,
    home: PathBuf,
    project: PathBuf,
    root: TempDir,
}

impl Fixture {
    /// Creates the directories and a project repository with one commit on
    /// `main`.
    fn new() -> TestResult<Self> {
        let root = tempfile::tempdir()?;
        let base = root.path().canonicalize()?;
        let home = base.join("home");
        let agentty_root = home.join(".agentty");
        let project = home.join("project");
        std::fs::create_dir_all(&agentty_root)?;
        std::fs::create_dir_all(&project)?;
        let bin = base.join("bin");
        std::fs::create_dir_all(&bin)?;
        let git = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|directory| directory.join("git"))
            .find(|path| path.is_file())
            .ok_or("git not found on PATH")?;
        std::os::unix::fs::symlink(git, bin.join("git"))?;
        for arguments in [
            &["init", "-b", "main"][..],
            &["config", "user.email", "test@test.com"],
            &["config", "user.name", "Test"],
            &["commit", "--allow-empty", "-m", "init"],
        ] {
            let status = std::process::Command::new("git")
                .args(arguments)
                .current_dir(&project)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("HOME", &home)
                .output()?
                .status;
            if !status.success() {
                return Err(format!("git {arguments:?} failed").into());
            }
        }

        Ok(Self {
            agentty_root,
            bin,
            home,
            project,
            root,
        })
    }

    /// Puts the scripted [`CLAUDE_STUB`] on `PATH` as the Claude Code CLI.
    fn with_claude(self) -> TestResult<Self> {
        let claude = self.bin.join("claude");
        std::fs::write(&claude, CLAUDE_STUB)?;
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755))?;

        Ok(self)
    }

    /// Returns a path inside the fixture for run inputs and outputs.
    fn file(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    /// Commits `contents` as the project file `name`, so a session's
    /// worktree starts with it.
    fn commit_file(&self, name: &str, contents: &str) -> TestResult {
        std::fs::write(self.project.join(name), contents)?;
        for arguments in [&["add", name][..], &["commit", "-m", "add a file"]] {
            let status = std::process::Command::new("git")
                .args(arguments)
                .current_dir(&self.project)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("HOME", &self.home)
                .output()?
                .status;
            if !status.success() {
                return Err(format!("git {arguments:?} failed").into());
            }
        }

        Ok(())
    }

    /// Runs `agentty run` in the project on the Claude Code CLI and
    /// [`CLAUDE_MODEL`], with `arguments` after them.
    async fn run_on_claude(&self, server: &MockServer, arguments: &[&str]) -> TestResult<Output> {
        let mut command = self.command(server);
        command
            .arg("--project")
            .arg(&self.project)
            .args(["--agent", "claude", "--model", CLAUDE_MODEL])
            .args(arguments);

        Ok(command.output().await?)
    }

    /// Runs `agentty run` in the project against `server`, with `arguments`
    /// after the project and model.
    async fn run(&self, server: &MockServer, arguments: &[&str]) -> TestResult<Output> {
        let mut command = self.command(server);
        command
            .arg("--project")
            .arg(&self.project)
            .args(["--model", MODEL])
            .args(arguments);

        Ok(command.output().await?)
    }

    /// Returns `agentty run` in this fixture's environment against `server`.
    fn command(&self, server: &MockServer) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(cargo_bin("agentty"));
        command
            .arg("run")
            .envs(PROVIDER_ENV)
            .env("AGENTTY_ROOT", &self.agentty_root)
            .env("HOME", &self.home)
            .env("MODEL_API_KEY", "test-key")
            .env("MODEL_API_BASE_URL", server.uri())
            .env("PATH", &self.bin)
            .kill_on_drop(true);

        command
    }
}

/// Returns a terminal session answer with `questions`.
fn answer(text: &str, questions: &Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "choices": [{
            "finish_reason": "stop",
            "message": {"content": json!({"answer": text, "questions": questions}).to_string()}
        }],
        "usage": {"prompt_tokens": 30, "completion_tokens": 7, "total_tokens": 37}
    }))
}

/// Mounts `response` for requests whose body contains `marker`, ahead of
/// mocks with a larger `priority`.
async fn respond(server: &MockServer, marker: &str, priority: u8, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains(marker))
        .respond_with(response)
        .with_priority(priority)
        .mount(server)
        .await;
}

/// Starts a provider that reviews a session's changes without suggestions,
/// titles the session, names its commits, and gives every other request no
/// mock claims a plain answer.
async fn provider() -> MockServer {
    let server = MockServer::start().await;
    for utility in [
        "Generate a concise, commit-style title",
        "Generate the canonical session commit message",
    ] {
        respond(
            &server,
            utility,
            1,
            ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{
                    "finish_reason": "stop",
                    "message": {"content": json!({"answer": "Add notes"}).to_string()}
                }]
            })),
        )
        .await;
    }
    respond(
        &server,
        "Review the Git diff for display in a terminal UI.",
        1,
        ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {"content": json!({
                    "candidate_decisions": [],
                    "project_impact": [REVIEW_IMPACT],
                    "suggestions": []
                }).to_string()}
            }]
        })),
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(answer("Done.", &json!([])))
        .with_priority(10)
        .mount(&server)
        .await;

    server
}

/// Reads the JSON summary at `path`.
fn summary(path: &Path) -> TestResult<Value> {
    Ok(serde_json::from_slice(&std::fs::read(path)?)?)
}

/// Returns the lines of a run's standard output without its `… ` progress
/// lines.
fn transcript_lines(stdout: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(stdout)
        .lines()
        .filter(|line| !line.starts_with("… "))
        .map(str::to_string)
        .collect()
}

/// Scripts a first turn that reads a missing file and writes notes in one
/// response, then answers, and a follow-up turn that answers again.
async fn notes_provider() -> MockServer {
    let server = provider().await;
    respond(
        &server,
        "Summarize the notes",
        2,
        answer(FOLLOW_UP_ANSWER, &json!([])),
    )
    .await;
    respond(
        &server,
        r#""tool_call_id":"call-write""#,
        3,
        answer(FIRST_ANSWER, &json!([])),
    )
    .await;
    respond(
        &server,
        "Create notes",
        4,
        ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "content": null,
                    "tool_calls": [
                        {
                            "id": "call-read",
                            "type": "function",
                            "function": {
                                "name": "read",
                                "arguments": json!({"path": "missing.txt"}).to_string()
                            }
                        },
                        {
                            "id": "call-write",
                            "type": "function",
                            "function": {
                                "name": "write",
                                "arguments": json!({
                                    "path": "notes.txt",
                                    "patch": "--- /dev/null\n+++ b/notes.txt\n@@ -0,0 +1 @@\n+harness\n"
                                }).to_string()
                            }
                        }
                    ]
                }
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12}
        })),
    )
    .await;

    server
}

#[tokio::test]
async fn a_run_streams_each_turn_and_summarizes_the_session_in_review() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    let server = notes_provider().await;
    Mock::given(method("POST"))
        .and(path("/v1/traces"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let prompt_file = fixture.file("prompt.txt");
    std::fs::write(&prompt_file, "Create notes")?;
    let json_out = fixture.file("summary.json");
    let traces = format!("{}/v1/traces", server.uri());

    // Act
    let output = fixture
        .run(
            &server,
            &[
                "--prompt-file",
                &prompt_file.to_string_lossy(),
                "--follow-up",
                "Summarize the notes",
                "--effort",
                "low",
                "--json-out",
                &json_out.to_string_lossy(),
                "--otlp-endpoint",
                &traces,
            ],
        )
        .await?;

    // Assert
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let first = stdout
        .find("> Create notes")
        .expect("first prompt streamed");
    let follow_up = stdout
        .find("> Summarize the notes")
        .expect("follow-up streamed");
    let first_answer = stdout.find(FIRST_ANSWER).expect("first answer streamed");
    let review = stdout.find("… Reviewing changes").expect("review streamed");
    assert!(first < first_answer && first_answer < review && review < follow_up);
    assert!(
        follow_up
            < stdout
                .find(FOLLOW_UP_ANSWER)
                .expect("follow-up answer streamed")
    );
    let summary = summary(&json_out)?;
    assert_eq!(summary["outcome"], "review");
    assert_eq!(summary["exit_code"], 0);
    assert_eq!(summary["model"], MODEL);
    assert_eq!(summary["answer"], FOLLOW_UP_ANSWER);
    assert_eq!(summary["questions"], json!([]));
    assert_eq!(summary["failure"], Value::Null);
    // The follow-up changed nothing, so no review replaced the one its
    // turn cleared.
    assert_eq!(summary["focused_review"], Value::Null);
    assert_eq!(
        summary["turns"],
        json!([
            {"attempts": null, "failure": null, "retry_wait_ms": null, "status": "completed"},
            {"attempts": null, "failure": null, "retry_wait_ms": null, "status": "completed"}
        ])
    );
    let finish_reasons = summary["requests"]
        .as_array()
        .expect("requests")
        .iter()
        .map(|request| request["finish_reason"].clone())
        .collect::<Vec<_>>();
    assert_eq!(
        finish_reasons,
        [json!("tool_calls"), json!("stop"), json!("stop")]
    );
    assert_eq!(summary["requests"][0]["tokens"]["input"], 10);
    assert_eq!(summary["requests"][1]["tokens"]["output"], 7);
    assert_eq!(summary["requests"][1]["tokens"]["reasoning"], Value::Null);
    assert!(summary["requests"][2]["duration_ms"].is_u64(), "{summary}");
    assert_eq!(summary["rejected_tool_calls"][0]["kind"], "ReadRejected");
    assert_eq!(summary["rejected_tool_calls"][0]["path"], "missing.txt");
    assert_eq!(summary["truncated_tool_call_responses"], 0);
    assert_eq!(
        summary["diff"],
        json!({"added_lines": 1, "deleted_lines": 0, "files": 1})
    );
    assert!(summary["tokens"]["input"].as_u64() >= Some(70), "{summary}");
    assert!(summary["wall_ms"].is_u64());
    assert_ne!(summary["session_id"].as_str().unwrap_or_default(), "");
    let exported = server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .any(|request| request.url.path() == "/v1/traces");
    assert!(exported, "the run exported no traces");

    Ok(())
}

/// Scripts a design prompt that asks [`QUESTION`] with two options and
/// answers [`CHOSEN_ANSWER`] once the first option is chosen.
async fn design_provider() -> MockServer {
    let server = provider().await;
    respond(
        &server,
        "Option Alpha",
        2,
        answer(CHOSEN_ANSWER, &json!([])),
    )
    .await;
    respond(
        &server,
        "Pick an approach",
        3,
        answer(
            "There are two ways.",
            &json!([{"options": ["Option Alpha", "Option Beta"], "text": QUESTION}]),
        ),
    )
    .await;

    server
}

#[tokio::test]
async fn a_question_stops_the_run_unless_its_first_option_answers_it() -> TestResult {
    // Arrange
    let stopping = Fixture::new()?;
    let answering = Fixture::new()?;
    let server = design_provider().await;
    let stopped_summary = stopping.file("summary.json");
    let answered_summary = answering.file("summary.json");

    // Act
    let stopped = stopping
        .run(
            &server,
            &[
                "--prompt",
                "Pick an approach",
                "--json-out",
                &stopped_summary.to_string_lossy(),
            ],
        )
        .await?;
    let answered = answering
        .run(
            &server,
            &[
                "--prompt",
                "Pick an approach",
                "--answer-questions",
                "first",
                "--json-out",
                &answered_summary.to_string_lossy(),
            ],
        )
        .await?;

    // Assert
    let stopped_stdout = String::from_utf8_lossy(&stopped.stdout);
    assert_eq!(stopped.status.code(), Some(5), "{stopped_stdout}");
    assert!(stopped_stdout.contains(&format!("? {QUESTION}\n  - Option Alpha\n  - Option Beta")));
    let stopped_summary = summary(&stopped_summary)?;
    assert_eq!(stopped_summary["outcome"], "question");
    assert_eq!(stopped_summary["questions"][0]["text"], QUESTION);
    assert_eq!(
        stopped_summary["questions"][0]["options"][0],
        "Option Alpha"
    );
    let answered_stdout = String::from_utf8_lossy(&answered.stdout);
    assert_eq!(answered.status.code(), Some(0), "{answered_stdout}");
    assert!(answered_stdout.contains(CHOSEN_ANSWER), "{answered_stdout}");
    let answered_summary = summary(&answered_summary)?;
    assert_eq!(answered_summary["outcome"], "review");
    assert_eq!(answered_summary["answer"], CHOSEN_ANSWER);
    assert_eq!(answered_summary["turns"].as_array().map(Vec::len), Some(2));

    Ok(())
}

#[tokio::test]
async fn a_rejected_key_fails_the_turn_and_an_overflow_cuts_it_off() -> TestResult {
    // Arrange
    let rejected = Fixture::new()?;
    let overflowing = Fixture::new()?;
    let rejecting_server = provider().await;
    respond(
        &rejecting_server,
        "Create notes",
        2,
        ResponseTemplate::new(401).set_body_json(json!({
            "error": {"message": "Invalid API key", "type": "authentication_error"}
        })),
    )
    .await;
    let overflowing_server = provider().await;
    respond(
        &overflowing_server,
        "Create notes",
        2,
        ResponseTemplate::new(400).set_body_json(json!({
            "error": {
                "code": "context_length_exceeded",
                "message": "This model's maximum context length was exceeded."
            }
        })),
    )
    .await;
    let rejected_summary = rejected.file("summary.json");
    let overflow_summary = overflowing.file("summary.json");

    // Act
    let failed = rejected
        .run(
            &rejecting_server,
            &[
                "--prompt",
                "Create notes",
                "--follow-up",
                "Never sent",
                "--json-out",
                &rejected_summary.to_string_lossy(),
            ],
        )
        .await?;
    let cut_off = overflowing
        .run(
            &overflowing_server,
            &[
                "--prompt",
                "Create notes",
                "--json-out",
                &overflow_summary.to_string_lossy(),
            ],
        )
        .await?;

    // Assert
    let failed_stdout = String::from_utf8_lossy(&failed.stdout);
    assert_eq!(failed.status.code(), Some(3), "{failed_stdout}");
    assert!(!failed_stdout.contains("> Never sent"), "{failed_stdout}");
    let rejected_summary = summary(&rejected_summary)?;
    assert_eq!(rejected_summary["outcome"], "failed");
    assert_eq!(rejected_summary["failure"], "auth");
    assert_eq!(
        rejected_summary["turns"],
        json!([{"attempts": 1, "failure": "auth", "retry_wait_ms": 0, "status": "failed"}])
    );
    let cut_off_stdout = String::from_utf8_lossy(&cut_off.stdout);
    assert_eq!(cut_off.status.code(), Some(4), "{cut_off_stdout}");
    let overflow_summary = summary(&overflow_summary)?;
    assert_eq!(overflow_summary["outcome"], "incomplete");
    assert_eq!(overflow_summary["failure"], "context_overflow");

    Ok(())
}

#[tokio::test]
async fn a_failed_turn_lists_the_requests_it_made_before_it_failed() -> TestResult {
    // Arrange: the turn's first request calls a tool, and the provider
    // rejects the request that carries the tool's result.
    let fixture = Fixture::new()?;
    let server = provider().await;
    respond(
        &server,
        r#""tool_call_id":"call-read""#,
        2,
        ResponseTemplate::new(401).set_body_json(json!({
            "error": {"message": "Invalid API key", "type": "authentication_error"}
        })),
    )
    .await;
    respond(
        &server,
        "Create notes",
        3,
        ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "content": null,
                    "tool_calls": [{
                        "id": "call-read",
                        "type": "function",
                        "function": {
                            "name": "read",
                            "arguments": json!({"path": "missing.txt"}).to_string()
                        }
                    }]
                }
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12}
        })),
    )
    .await;
    let json_out = fixture.file("summary.json");

    // Act
    let output = fixture
        .run(
            &server,
            &[
                "--prompt",
                "Create notes",
                "--json-out",
                &json_out.to_string_lossy(),
            ],
        )
        .await?;

    // Assert
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(3), "{stdout}");
    let summary = summary(&json_out)?;
    assert_eq!(
        summary["turns"],
        json!([{"attempts": 1, "failure": "auth", "retry_wait_ms": 0, "status": "failed"}])
    );
    let requests = summary["requests"].as_array().expect("requests");
    assert_eq!(requests.len(), 1, "{summary}");
    assert_eq!(requests[0]["finish_reason"], "tool_calls");
    assert_eq!(requests[0]["purpose"], "Turn");
    assert_eq!(
        requests[0]["tokens"],
        json!({
            "cache_read": null,
            "cache_write": null,
            "input": 10,
            "output": 2,
            "reasoning": null
        })
    );
    assert_eq!(requests[0]["discarded_responses"], json!([]));
    assert!(requests[0]["duration_ms"].is_u64(), "{summary}");
    assert_eq!(requests[0]["attempts"], 1, "{summary}");
    assert_eq!(requests[0]["retry_wait_ms"], 0, "{summary}");
    assert_eq!(summary["rejected_tool_calls"][0]["kind"], "ReadRejected");

    Ok(())
}

#[tokio::test]
async fn a_turn_whose_retried_request_failed_reports_its_attempts_and_wait() -> TestResult {
    // Arrange: the provider is overloaded once, so the request is retried
    // after a backoff, and then rejects the key, which is not retried.
    let fixture = Fixture::new()?;
    let server = provider().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains("Create notes"))
        .respond_with(ResponseTemplate::new(503).set_body_json(json!({
            "error": {"message": "Overloaded", "type": "server_error"}
        })))
        .with_priority(2)
        .up_to_n_times(1)
        .mount(&server)
        .await;
    respond(
        &server,
        "Create notes",
        3,
        ResponseTemplate::new(401).set_body_json(json!({
            "error": {"message": "Invalid API key", "type": "authentication_error"}
        })),
    )
    .await;
    let json_out = fixture.file("summary.json");

    // Act
    let output = fixture
        .run(
            &server,
            &[
                "--prompt",
                "Create notes",
                "--json-out",
                &json_out.to_string_lossy(),
            ],
        )
        .await?;

    // Assert
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(3), "{stdout}");
    let summary = summary(&json_out)?;
    assert_eq!(summary["failure"], "auth", "{summary}");
    let turns = summary["turns"].as_array().expect("turns");
    assert_eq!(turns.len(), 1, "{summary}");
    assert_eq!(turns[0]["status"], "failed", "{summary}");
    assert_eq!(turns[0]["failure"], "auth", "{summary}");
    assert_eq!(turns[0]["attempts"], 2, "{summary}");
    assert!(
        turns[0]["retry_wait_ms"]
            .as_u64()
            .is_some_and(|wait| wait > 0),
        "{summary}"
    );

    Ok(())
}

#[tokio::test]
async fn a_run_that_cannot_start_or_report_exits_with_the_error() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    let server = provider().await;
    let unwritable = fixture.file("missing-directory/summary.json");
    let missing_prompt = fixture.file("missing-prompt.txt");

    // Act
    let unknown_model = fixture
        .command(&server)
        .args(["--model", "kimi-k3", "--prompt", "Hello", "--project"])
        .arg(&fixture.project)
        .output()
        .await?;
    let unreadable_prompt = fixture
        .run(
            &server,
            &["--prompt-file", &missing_prompt.to_string_lossy()],
        )
        .await?;
    let missing_project = fixture
        .command(&server)
        .args(["--model", MODEL, "--prompt", "Hello", "--project"])
        .arg(fixture.file("missing-project"))
        .output()
        .await?;
    let unreported = fixture
        .run(
            &server,
            &[
                "--prompt",
                "Hello",
                "--json-out",
                &unwritable.to_string_lossy(),
            ],
        )
        .await?;

    // Assert
    let stderr = |output: &Output| String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(unknown_model.status.code(), Some(1));
    assert!(
        stderr(&unknown_model).contains("`kimi-k3` is not an available harness model"),
        "{}",
        stderr(&unknown_model)
    );
    assert_eq!(unreadable_prompt.status.code(), Some(1));
    assert!(stderr(&unreadable_prompt).contains("Failed to read the prompt file"));
    assert_eq!(missing_project.status.code(), Some(1));
    assert!(stderr(&missing_project).contains("Failed to open the project"));
    assert_eq!(unreported.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&unreported.stdout).contains("Done."));
    assert!(stderr(&unreported).contains("Failed to write the run summary"));

    Ok(())
}

#[tokio::test]
async fn a_run_on_an_agent_cli_summarizes_its_session_without_harness_turns() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?.with_claude()?;
    let server = provider().await;
    let json_out = fixture.file("summary.json");

    // Act
    let output = fixture
        .run_on_claude(
            &server,
            &[
                "--prompt",
                "Create notes",
                "--follow-up",
                "Summarize the notes",
                "--json-out",
                &json_out.to_string_lossy(),
            ],
        )
        .await?;

    // Assert
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let first_answer = stdout.find(FIRST_ANSWER).expect("first answer streamed");
    let follow_up = stdout
        .find("> Summarize the notes")
        .expect("follow-up streamed");
    assert!(first_answer < follow_up, "{stdout}");
    let summary = summary(&json_out)?;
    assert_eq!(summary["agent"], "claude");
    assert_eq!(summary["model"], CLAUDE_MODEL);
    assert_eq!(summary["outcome"], "review");
    assert_eq!(summary["exit_code"], 0);
    assert_eq!(summary["answer"], FOLLOW_UP_ANSWER);
    assert_eq!(summary["failure"], Value::Null);
    assert_eq!(summary["turns"], json!([]));
    assert_eq!(summary["requests"], json!([]));
    assert_eq!(summary["rejected_tool_calls"], json!([]));
    assert_eq!(summary["repaired_tool_calls"], json!([]));
    assert_eq!(summary["truncated_tool_call_responses"], 0);
    assert_eq!(
        summary["diff"],
        json!({"added_lines": 1, "deleted_lines": 0, "files": 1})
    );
    let tokens = &summary["tokens"];
    assert!(tokens["input"].as_u64() >= Some(60), "{summary}");
    assert!(tokens["output"].as_u64() >= Some(10), "{summary}");
    assert!(tokens["cache_read"].as_u64() >= Some(14), "{summary}");
    assert!(tokens["cache_write"].as_u64() >= Some(6), "{summary}");
    let harness_requests = server.received_requests().await.unwrap_or_default();
    assert!(harness_requests.is_empty(), "{harness_requests:?}");

    Ok(())
}

#[tokio::test]
async fn an_agent_cli_turn_that_fails_or_asks_ends_the_run_as_a_harness_one_does() -> TestResult {
    // Arrange
    let failing = Fixture::new()?.with_claude()?;
    let asking = Fixture::new()?.with_claude()?;
    let server = provider().await;
    let failed_summary = failing.file("summary.json");
    let asked_summary = asking.file("summary.json");

    // Act
    let failed = failing
        .run_on_claude(
            &server,
            &[
                "--prompt",
                "Break the turn",
                "--follow-up",
                "Never sent",
                "--json-out",
                &failed_summary.to_string_lossy(),
            ],
        )
        .await?;
    let asked = asking
        .run_on_claude(
            &server,
            &[
                "--prompt",
                "Pick an approach",
                "--json-out",
                &asked_summary.to_string_lossy(),
            ],
        )
        .await?;

    // Assert
    let failed_stdout = String::from_utf8_lossy(&failed.stdout);
    assert_eq!(failed.status.code(), Some(3), "{failed_stdout}");
    assert!(!failed_stdout.contains("> Never sent"), "{failed_stdout}");
    let failed_summary = summary(&failed_summary)?;
    assert_eq!(failed_summary["agent"], "claude");
    assert_eq!(failed_summary["outcome"], "failed");
    assert_eq!(failed_summary["answer"], Value::Null);
    assert!(
        failed_summary["failure"]
            .as_str()
            .is_some_and(|failure| failure.contains(CLAUDE_FAILURE)),
        "{failed_summary}"
    );
    let asked_stdout = String::from_utf8_lossy(&asked.stdout);
    assert_eq!(asked.status.code(), Some(5), "{asked_stdout}");
    let asked_summary = summary(&asked_summary)?;
    assert_eq!(asked_summary["outcome"], "question");
    assert_eq!(asked_summary["questions"][0]["text"], QUESTION);

    Ok(())
}

#[tokio::test]
async fn an_agent_cli_run_continues_past_a_first_option_and_a_turn_without_answer_text()
-> TestResult {
    // Arrange
    let answering = Fixture::new()?.with_claude()?;
    let silent = Fixture::new()?.with_claude()?;
    let server = provider().await;
    let answered_summary = answering.file("summary.json");
    let silent_summary = silent.file("summary.json");

    // Act
    let answered = answering
        .run_on_claude(
            &server,
            &[
                "--prompt",
                "Pick an approach",
                "--answer-questions",
                "first",
                "--json-out",
                &answered_summary.to_string_lossy(),
            ],
        )
        .await?;
    let continued = silent
        .run_on_claude(
            &server,
            &[
                "--prompt",
                "Stay silent",
                "--follow-up",
                "Summarize the notes",
                "--json-out",
                &silent_summary.to_string_lossy(),
            ],
        )
        .await?;

    // Assert
    let answered_stdout = String::from_utf8_lossy(&answered.stdout);
    assert_eq!(answered.status.code(), Some(0), "{answered_stdout}");
    let answered_summary = summary(&answered_summary)?;
    assert_eq!(answered_summary["outcome"], "review");
    assert_eq!(answered_summary["answer"], CHOSEN_ANSWER);
    let continued_stdout = String::from_utf8_lossy(&continued.stdout);
    assert_eq!(continued.status.code(), Some(0), "{continued_stdout}");
    assert!(
        continued_stdout.contains("> Summarize the notes"),
        "{continued_stdout}"
    );
    let silent_summary = summary(&silent_summary)?;
    assert_eq!(silent_summary["outcome"], "review");
    assert_eq!(silent_summary["failure"], Value::Null);
    assert_eq!(silent_summary["answer"], FOLLOW_UP_ANSWER);
    assert_eq!(silent_summary["diff"]["files"], 1);

    Ok(())
}

#[tokio::test]
async fn a_turn_without_an_answer_or_changes_settles_and_the_follow_up_is_sent() -> TestResult {
    // Arrange
    let harness = Fixture::new()?;
    let claude = Fixture::new()?.with_claude()?;
    let server = provider().await;
    respond(&server, "Summarize the notes", 2, answer("", &json!([]))).await;
    respond(&server, "Do nothing", 3, answer("", &json!([]))).await;
    let harness_summary = harness.file("summary.json");
    let claude_summary = claude.file("summary.json");
    let messages = [
        "--prompt",
        "Do nothing",
        "--follow-up",
        "Summarize the notes",
    ];

    // Act
    let on_harness = harness
        .run(
            &server,
            &[
                &messages[..],
                &["--json-out", &harness_summary.to_string_lossy()],
            ]
            .concat(),
        )
        .await?;
    let on_claude = claude
        .run_on_claude(
            &server,
            &[
                &messages[..],
                &["--json-out", &claude_summary.to_string_lossy()],
            ]
            .concat(),
        )
        .await?;

    // Assert
    let harness_stdout = String::from_utf8_lossy(&on_harness.stdout);
    assert_eq!(on_harness.status.code(), Some(0), "{harness_stdout}");
    assert!(
        harness_stdout.contains("> Summarize the notes"),
        "{harness_stdout}"
    );
    let harness_summary = summary(&harness_summary)?;
    assert_eq!(harness_summary["outcome"], "review");
    assert_eq!(harness_summary["answer"], Value::Null);
    assert_eq!(harness_summary["failure"], Value::Null);
    assert_eq!(harness_summary["diff"]["files"], 0);
    assert_eq!(
        harness_summary["turns"],
        json!([
            {"attempts": null, "failure": null, "retry_wait_ms": null, "status": "completed"},
            {"attempts": null, "failure": null, "retry_wait_ms": null, "status": "completed"}
        ])
    );
    let claude_stdout = String::from_utf8_lossy(&on_claude.stdout);
    assert_eq!(on_claude.status.code(), Some(0), "{claude_stdout}");
    let silent_prompt = claude_stdout
        .find("> Do nothing")
        .expect("silent prompt streamed");
    let follow_up = claude_stdout
        .find("> Summarize the notes")
        .expect("follow-up streamed");
    assert!(silent_prompt < follow_up, "{claude_stdout}");
    assert!(claude_stdout.contains(FOLLOW_UP_ANSWER), "{claude_stdout}");
    let claude_summary = summary(&claude_summary)?;
    assert_eq!(claude_summary["outcome"], "review");
    assert_eq!(claude_summary["answer"], FOLLOW_UP_ANSWER);
    assert_eq!(claude_summary["failure"], Value::Null);
    assert_eq!(claude_summary["diff"]["files"], 0);

    Ok(())
}

#[tokio::test]
async fn an_agent_cli_run_names_the_models_it_offers_or_its_missing_executable() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?.with_claude()?;
    let server = provider().await;

    // Act
    let harness_only_model = fixture
        .command(&server)
        .args(["--agent", "claude", "--model", MODEL, "--prompt", "Hello"])
        .arg("--project")
        .arg(&fixture.project)
        .output()
        .await?;
    let missing_cli = fixture
        .command(&server)
        .args(["--agent", "codex", "--model", "gpt-6.1-sol"])
        .args(["--prompt", "Hello", "--project"])
        .arg(&fixture.project)
        .output()
        .await?;
    let unknown_agent = fixture
        .command(&server)
        .args(["--agent", "cursor", "--model", MODEL, "--prompt", "Hello"])
        .arg("--project")
        .arg(&fixture.project)
        .output()
        .await?;

    // Assert
    let stderr = |output: &Output| String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(harness_only_model.status.code(), Some(1));
    assert!(
        stderr(&harness_only_model).contains(&format!(
            "Model `{MODEL}` is not an available claude model. Available: "
        )) && stderr(&harness_only_model).contains(CLAUDE_MODEL),
        "{}",
        stderr(&harness_only_model)
    );
    assert_eq!(missing_cli.status.code(), Some(1));
    assert!(
        stderr(&missing_cli).contains("Agent `codex` is not available"),
        "{}",
        stderr(&missing_cli)
    );
    assert_eq!(unknown_agent.status.code(), Some(2));
    assert!(
        stderr(&unknown_agent).contains("invalid value 'cursor' for '--agent <KIND>'"),
        "{}",
        stderr(&unknown_agent)
    );

    Ok(())
}

#[tokio::test]
async fn a_turn_that_changes_files_reports_their_focused_review() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    let server = notes_provider().await;
    let json_out = fixture.file("summary.json");

    // Act
    let output = fixture
        .run(
            &server,
            &[
                "--prompt",
                "Create notes",
                "--json-out",
                &json_out.to_string_lossy(),
            ],
        )
        .await?;

    // Assert
    assert_eq!(output.status.code(), Some(0));
    let summary = summary(&json_out)?;
    let review = summary["focused_review"]["ready"]
        .as_str()
        .unwrap_or_default();
    assert!(review.contains(REVIEW_IMPACT), "{summary}");

    Ok(())
}

/// Model of the scripted Muse provider other than [`MODEL`].
const DELEGATE_MODEL: &str = "muse-spark-1.3-contributor";
/// Line of the project's `notes.txt` a delegated child cites.
const DELEGATED_FACT: &str = "The harness keeps its history in harness.db";
/// Start of the system prompt only a delegated child receives.
const CHILD_PROMPT: &str = "You answer one question about a repository";

/// Scripts a turn whose model calls `delegate` for `Find the history` and
/// answers once the call has a result, and a child that cites
/// [`DELEGATED_FACT`] in `notes.txt`.
async fn delegating_provider() -> MockServer {
    let server = provider().await;
    let child_answer = json!({
        "summary": "History is in harness.db.",
        "found": true,
        "locations": [{"path": "notes.txt", "line": 1, "quote": DELEGATED_FACT}]
    });
    respond(
        &server,
        CHILD_PROMPT,
        2,
        ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {"content": child_answer.to_string()}
            }],
            "usage": {"prompt_tokens": 20, "completion_tokens": 5, "total_tokens": 25}
        })),
    )
    .await;
    respond(
        &server,
        r#""tool_call_id":"call-delegate""#,
        3,
        answer("History is in harness.db.", &json!([])),
    )
    .await;
    respond(
        &server,
        "Find the history",
        4,
        ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "content": null,
                    "tool_calls": [{
                        "id": "call-delegate",
                        "type": "function",
                        "function": {
                            "name": "delegate",
                            "arguments": json!({"question": "Where is the history?"}).to_string()
                        }
                    }]
                }
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12}
        })),
    )
    .await;

    server
}

/// Runs `Find the history` in a fresh project holding `notes.txt` with the
/// delegation `arguments` and the extra `environment`, and returns the
/// run's exit code and summary.
async fn delegating_run(
    server: &MockServer,
    environment: &[(&str, &str)],
    arguments: &[&str],
) -> TestResult<(Option<i32>, Value)> {
    let fixture = Fixture::new()?;
    fixture.commit_file("notes.txt", &format!("{DELEGATED_FACT}\n"))?;
    let json_out = fixture.file("summary.json");
    let output = fixture
        .command(server)
        .envs(environment.iter().copied())
        .arg("--project")
        .arg(&fixture.project)
        .args(["--model", MODEL, "--prompt", "Find the history"])
        .arg("--json-out")
        .arg(&json_out)
        .args(arguments)
        .output()
        .await?;

    Ok((output.status.code(), summary(&json_out)?))
}

/// Returns how many of the requests `server` received hold `marker`.
async fn requests_holding(server: &MockServer, marker: &str) -> usize {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|request| String::from_utf8_lossy(&request.body).contains(marker))
        .count()
}

#[tokio::test]
async fn a_delegating_run_reports_its_children_apart_from_its_own_requests() -> TestResult {
    // Arrange
    let server = delegating_provider().await;

    // Act: the three runs share nothing but the scripted provider.
    let (off, same, smaller) = tokio::join!(
        delegating_run(&server, &[], &[]),
        delegating_run(&server, &[], &["--delegate"]),
        delegating_run(
            &server,
            &[],
            &["--delegate", "--delegate-model", DELEGATE_MODEL]
        ),
    );
    let ((off_code, off), (same_code, same), (smaller_code, smaller)) = (off?, same?, smaller?);

    // Assert
    assert_eq!(
        (off_code, same_code, smaller_code),
        (Some(0), Some(0), Some(0))
    );
    // Without the flag the turn offers no `delegate` tool, so the call the
    // scripted model makes anyway is answered as unavailable.
    assert_eq!(off["delegation"], json!({"mode": "off", "model": null}));
    assert_eq!(off["delegate_calls"], json!([]));
    assert_eq!(off["rejected_tool_calls"][0]["kind"], "Unavailable");
    assert_eq!(off["turn_usage"]["lead"], off["turn_usage"]["total"]);
    assert_eq!(off["turn_usage"]["total"]["requests"], 2);
    assert_eq!(off["turn_usage"]["total"]["tokens"]["input"], 10 + 30);
    for (summary, model) in [(&same, Value::Null), (&smaller, json!(DELEGATE_MODEL))] {
        assert_eq!(summary["outcome"], "review", "{summary}");
        assert_eq!(summary["answer"], "History is in harness.db.");
        assert_eq!(summary["delegation"], json!({"mode": "on", "model": model}));
        assert_eq!(
            summary["delegate_calls"],
            json!([{"corrections": 0, "model_requests": 1, "status": "verified", "tool_calls": 0}])
        );
        assert_eq!(summary["rejected_tool_calls"], json!([]));
        let delegated = summary["requests"]
            .as_array()
            .expect("requests")
            .iter()
            .map(|request| request["delegated"].clone())
            .collect::<Vec<_>>();
        assert_eq!(delegated, [json!(false), json!(true), json!(false)]);
        // The child's one request adds its tokens to the lead's two.
        let usage = &summary["turn_usage"];
        assert_eq!(usage["lead"]["requests"], 2, "{summary}");
        assert_eq!(usage["lead"]["tokens"]["input"], 10 + 30);
        assert_eq!(usage["lead"]["tokens"]["output"], 2 + 7);
        assert_eq!(usage["total"]["requests"], 3);
        assert_eq!(usage["total"]["tokens"]["input"], 10 + 20 + 30);
        assert_eq!(usage["total"]["tokens"]["output"], 2 + 5 + 7);
        // The harness prices every request of a metered model, so the
        // child's cost comes on top of the lead's.
        let lead_cost = usage["lead"]["cost_micro_usd"].as_u64();
        let total_cost = usage["total"]["cost_micro_usd"].as_u64();
        assert!(lead_cost.is_some_and(|cost| cost > 0), "{summary}");
        assert!(total_cost > lead_cost, "{summary}");
    }
    // Title generation is utility work, which never offers the tool.
    let titles = "Generate a concise, commit-style title";
    assert!(requests_holding(&server, titles).await >= 3);
    let delegating_titles = server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .filter(|body| body.contains(titles) && body.contains(r#""name":"delegate""#))
        .count();
    assert_eq!(delegating_titles, 0);
    assert_eq!(
        smaller["requests"][1]["model"],
        format!("muse/{DELEGATE_MODEL}")
    );
    let mut child_models = server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter_map(|request| serde_json::from_slice::<Value>(&request.body).ok())
        .filter(|body| body.to_string().contains(CHILD_PROMPT))
        .filter_map(|body| body["model"].as_str().map(str::to_string))
        .collect::<Vec<_>>();
    child_models.sort();
    assert_eq!(child_models, [MODEL, DELEGATE_MODEL]);

    Ok(())
}

#[tokio::test]
async fn a_run_cannot_delegate_on_an_agent_cli_or_to_another_providers_model() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?.with_claude()?;
    let server = delegating_provider().await;
    let endpoint = server.uri();
    let qwen = [
        ("DASHSCOPE_API_KEY", "test-key"),
        ("DASHSCOPE_BASE_URL", endpoint.as_str()),
    ];

    // Act
    let (on_claude, other_provider) = tokio::join!(
        fixture.run_on_claude(&server, &["--prompt", "Find the history", "--delegate"]),
        delegating_run(
            &server,
            &qwen,
            &["--delegate", "--delegate-model", "qwen-plus"]
        ),
    );
    let (on_claude, (other_provider_code, other_provider)) = (on_claude?, other_provider?);

    // Assert
    assert_eq!(on_claude.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&on_claude.stderr)
            .contains("`--delegate` needs the native harness"),
        "{on_claude:?}"
    );
    // An available model of another provider passes the run's own check,
    // and the turn refuses it before its first request.
    assert_eq!(other_provider_code, Some(3), "{other_provider}");
    assert!(
        other_provider["failure"]
            .as_str()
            .unwrap_or_default()
            .contains("Cannot delegate to model `qwen-plus`: provider `qwen` serves it"),
        "{other_provider}"
    );
    assert_eq!(other_provider["turn_usage"]["total"]["requests"], 0);

    Ok(())
}

#[tokio::test]
async fn an_unavailable_delegate_model_stops_the_run_before_it_creates_a_session() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    let server = delegating_provider().await;

    // Act
    let output = fixture
        .run(
            &server,
            &[
                "--prompt",
                "Find the history",
                "--delegate",
                "--delegate-model",
                "claude-haiku-5-5",
            ],
        )
        .await?;

    // Assert
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "`--delegate-model`: Model `claude-haiku-5-5` is not an available harness model. \
             Available: "
        ) && stderr.contains(MODEL),
        "{stderr}"
    );
    // No session: no worktree beside the project, and no model request.
    let worktrees = std::process::Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(&fixture.project)
        .output()?;
    let worktrees = String::from_utf8_lossy(&worktrees.stdout);
    assert_eq!(worktrees.matches("worktree ").count(), 1, "{worktrees}");
    assert_eq!(
        server.received_requests().await.unwrap_or_default().len(),
        0
    );

    Ok(())
}

#[tokio::test]
async fn a_run_on_a_gateway_model_without_a_list_price_reports_the_cost_its_endpoint_charged()
-> TestResult {
    // Arrange
    // A gateway behind the OpenAI-compatible provider reports what it
    // charged for the turn's response with its usage.
    let fixture = Fixture::new()?;
    let server = provider().await;
    respond(
        &server,
        "Ask the gateway",
        2,
        ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {"content": json!({"answer": "Charged.", "questions": []}).to_string()}
            }],
            "usage": {"prompt_tokens": 30, "completion_tokens": 7, "total_tokens": 37,
                      "cost": 0.000_859_836}
        })),
    )
    .await;
    let json_out = fixture.file("summary.json");
    let mut command = fixture.command(&server);
    command
        .env("OPENAI_COMPATIBLE_BASE_URL", server.uri())
        .env("OPENAI_COMPATIBLE_CONTEXT_WINDOW", "40960")
        .env("OPENAI_COMPATIBLE_MODEL", "gateway-model")
        .arg("--project")
        .arg(&fixture.project)
        .args(["--model", "openai-compatible/gateway-model"])
        .args(["--prompt", "Ask the gateway", "--json-out"])
        .arg(&json_out);

    // Act
    let output = command.output().await?;

    // Assert
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let summary = summary(&json_out)?;
    assert_eq!(summary["answer"], "Charged.");
    assert_eq!(summary["cost"]["charge_micro_usd"], 860, "{summary}");
    assert_eq!(summary["cost"]["upper_bound"], false);
    // The turn's response reported its usage; only the request that titled
    // the session reported none, which leaves the cost incomplete.
    assert_eq!(summary["requests"][0]["unreported_responses"], 0);
    assert_eq!(summary["cost"]["incomplete"], true, "{summary}");
    assert_eq!(summary["cost"]["unreported_requests"], 1, "{summary}");

    Ok(())
}

#[tokio::test]
async fn a_run_that_passes_its_cost_cap_stops_before_its_next_request_and_exits_6() -> TestResult {
    // Arrange
    // A gateway charges $0.01 for the turn's first response, a tool call,
    // which takes the run past its $0.005 cap before the request that
    // would carry the tool's result.
    let fixture = Fixture::new()?;
    let server = provider().await;
    respond(
        &server,
        r#""tool_call_id":"call-read""#,
        2,
        answer("Never answered.", &json!([])),
    )
    .await;
    respond(
        &server,
        "Read the notes",
        3,
        ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "content": null,
                    "tool_calls": [{
                        "id": "call-read",
                        "type": "function",
                        "function": {
                            "name": "read",
                            "arguments": json!({"path": "missing.txt"}).to_string()
                        }
                    }]
                }
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12,
                      "cost": 0.01}
        })),
    )
    .await;
    let json_out = fixture.file("summary.json");
    let mut command = fixture.command(&server);
    command
        .env("OPENAI_COMPATIBLE_BASE_URL", server.uri())
        .env("OPENAI_COMPATIBLE_CONTEXT_WINDOW", "40960")
        .env("OPENAI_COMPATIBLE_MODEL", "gateway-model")
        .arg("--project")
        .arg(&fixture.project)
        .args(["--model", "openai-compatible/gateway-model"])
        .args(["--prompt", "Read the notes", "--follow-up", "Never sent"])
        .args(["--max-cost-usd", "0.005", "--json-out"])
        .arg(&json_out);

    // Act
    let output = command.output().await?;

    // Assert
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(6),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!stdout.contains("> Never sent"), "{stdout}");
    assert!(
        stdout.contains(
            "[Cost Cap] Stopped at the cost cap of $0.005: the harness model requests cost $0.01 \
             so far."
        ),
        "{stdout}"
    );
    let summary = summary(&json_out)?;
    assert_eq!(summary["outcome"], "cost_cap");
    assert_eq!(summary["exit_code"], 6);
    assert_eq!(summary["failure"], "budget_exhausted:cost");
    assert_eq!(
        summary["turns"],
        json!([{
            "attempts": null,
            "failure": "budget_exhausted:cost",
            "retry_wait_ms": null,
            "status": "failed"
        }])
    );
    assert_eq!(summary["cost"]["cap_micro_usd"], 5_000, "{summary}");
    assert_eq!(summary["cost"]["charge_micro_usd"], 10_000, "{summary}");
    let answered = server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .any(|request| String::from_utf8_lossy(&request.body).contains("call-read\""));
    assert!(!answered, "the request past the cap was sent");

    Ok(())
}

#[tokio::test]
async fn a_cost_cap_below_one_request_estimate_refuses_the_first_request_and_names_it() -> TestResult
{
    // Arrange
    // Each priced request reserves its model's whole output limit, so a
    // one-micro-dollar cap refuses the first one before it is sent.
    let fixture = Fixture::new()?;
    let server = provider().await;
    let json_out = fixture.file("summary.json");

    // Act
    let output = fixture
        .run(
            &server,
            &[
                "--prompt",
                "Create notes",
                "--max-cost-usd",
                "0.000001",
                "--json-out",
                &json_out.to_string_lossy(),
            ],
        )
        .await?;

    // Assert
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(6),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains(
            "[Cost Cap] Stopped at the cost cap of $0.000001: the harness model requests cost \
             $0.00 so far. The next request was estimated at $"
        ),
        "{stdout}"
    );
    let summary = summary(&json_out)?;
    assert_eq!(summary["outcome"], "cost_cap");
    assert_eq!(summary["failure"], "budget_exhausted:cost");
    let sent = server.received_requests().await.unwrap_or_default();
    assert_eq!(sent.len(), 0, "a request past the cap was sent");

    Ok(())
}

#[tokio::test]
async fn a_cost_cap_on_an_agent_cli_is_rejected_before_the_run_starts() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?.with_claude()?;
    let server = provider().await;
    let json_out = fixture.file("summary.json");

    // Act
    let output = fixture
        .run_on_claude(
            &server,
            &[
                "--prompt",
                "Create notes",
                "--max-cost-usd",
                "1",
                "--json-out",
                &json_out.to_string_lossy(),
            ],
        )
        .await?;

    // Assert
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("`--max-cost-usd` needs `--agent harness`: `claude` reports"),
        "{stderr}"
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
    assert!(!json_out.exists());
    assert!(std::fs::read_dir(&fixture.agentty_root)?.next().is_none());

    Ok(())
}

#[tokio::test]
async fn a_response_cut_off_inside_its_stream_is_listed_and_leaves_the_cost_incomplete()
-> TestResult {
    // Arrange: the turn's first response streams an answer that repeats
    // itself and is stopped before its provider reported usage; the second
    // answers with usage.
    let fixture = Fixture::new()?;
    let server = provider().await;
    let chunk = |text: &str| {
        let chunk = json!({"choices": [{"index": 0, "delta": {"content": text}}]});

        format!("data: {chunk}\n\n")
    };
    let mut repeating = chunk(r#"{"answer":"Done.\n\n"#);
    repeating.push_str(&chunk(r"\n.\n").repeat(2_000));
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains("Loop once"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(repeating, "text/event-stream"))
        .up_to_n_times(1)
        .with_priority(2)
        .mount(&server)
        .await;
    let json_out = fixture.file("summary.json");

    // Act
    let output = fixture
        .run(
            &server,
            &[
                "--prompt",
                "Loop once",
                "--json-out",
                &json_out.to_string_lossy(),
            ],
        )
        .await?;

    // Assert: the stopped response is listed for its request with unknown
    // usage, never as zero, and the run's cost says it is incomplete.
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let summary = summary(&json_out)?;
    assert_eq!(summary["answer"], "Done.");
    let requests = summary["requests"].as_array().expect("requests");
    let turn: Vec<_> = requests
        .iter()
        .filter(|request| request["purpose"] == "Turn")
        .collect();
    assert_eq!(turn.len(), 2, "{summary}");
    assert_eq!(turn[0]["rejected_output"], true, "{summary}");
    assert_eq!(turn[0]["unreported_responses"], 1, "{summary}");
    assert_eq!(turn[0]["tokens"]["input"], Value::Null, "{summary}");
    let discarded = turn[0]["discarded_responses"]
        .as_array()
        .expect("discarded responses");
    assert_eq!(discarded.len(), 1, "{summary}");
    assert_eq!(discarded[0]["input"], Value::Null, "{summary}");
    assert_eq!(discarded[0]["output"], Value::Null, "{summary}");
    assert!(
        discarded[0]["output_chars"]
            .as_u64()
            .is_some_and(|chars| chars > 20),
        "{summary}"
    );
    assert_eq!(turn[1]["unreported_responses"], 0, "{summary}");
    assert_eq!(turn[1]["discarded_responses"], json!([]), "{summary}");
    assert_eq!(turn[1]["tokens"]["input"], 30, "{summary}");
    assert_eq!(summary["cost"]["incomplete"], true, "{summary}");
    // The stopped response adds no unreported request: only the request
    // that titled the session, whose mocked answer reports no usage, is.
    assert_eq!(summary["cost"]["unreported_requests"], 1, "{summary}");
    // The answered request keeps its known charge in the total.
    let answered_cost = turn[1]["cost_micro_usd"]
        .as_u64()
        .ok_or("the answered request should be priced")?;
    assert!(answered_cost > 0, "{summary}");
    assert_eq!(
        summary["cost"]["charge_micro_usd"], answered_cost,
        "{summary}"
    );

    Ok(())
}

#[tokio::test]
async fn a_request_answered_after_a_failed_stream_keeps_its_charge_in_the_total() -> TestResult {
    // Arrange: the first response streams some text and then fails inside
    // its stream without usage, so the request is sent again and answered.
    let fixture = Fixture::new()?;
    let server = provider().await;
    let partial = json!({"choices": [{"index": 0, "delta": {"content": "Partial"}}]});
    let failure = json!({"choices": [],
        "error": {"code": 504, "message": "Upstream idle timeout exceeded"}});
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains("Fail once"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            format!("data: {partial}\n\ndata: {failure}\n\n"),
            "text/event-stream",
        ))
        .up_to_n_times(1)
        .with_priority(2)
        .mount(&server)
        .await;
    let json_out = fixture.file("summary.json");

    // Act
    let output = fixture
        .run(
            &server,
            &[
                "--prompt",
                "Fail once",
                "--json-out",
                &json_out.to_string_lossy(),
            ],
        )
        .await?;

    // Assert: the request keeps its tokens and cost beside the discarded
    // response, and the total is the sum of the requests' costs, marked as
    // a lower bound.
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let summary = summary(&json_out)?;
    let requests = summary["requests"].as_array().expect("requests");
    assert_eq!(requests.len(), 1, "{summary}");
    assert_eq!(requests[0]["attempts"], 2, "{summary}");
    assert_eq!(requests[0]["tokens"]["input"], 30, "{summary}");
    assert_eq!(requests[0]["unreported_responses"], 1, "{summary}");
    assert_eq!(
        requests[0]["discarded_responses"],
        json!([{
            "cache_read": null,
            "cache_write": null,
            "input": null,
            "output": null,
            "output_chars": 7,
            "reasoning": null
        }]),
        "{summary}"
    );
    let per_request: u64 = requests
        .iter()
        .filter_map(|request| request["cost_micro_usd"].as_u64())
        .sum();
    assert!(per_request > 0, "{summary}");
    assert_eq!(
        summary["cost"]["charge_micro_usd"], per_request,
        "{summary}"
    );
    assert_eq!(summary["cost"]["incomplete"], true, "{summary}");
    assert_eq!(summary["cost"]["unreported_requests"], 1, "{summary}");
    assert_eq!(summary["tokens"]["input"], 30, "{summary}");

    Ok(())
}

#[tokio::test]
async fn a_run_whose_every_response_reports_usage_has_a_complete_cost() -> TestResult {
    // Arrange: a priced model answers the turn, and the request that titles
    // the session reports its usage too.
    let fixture = Fixture::new()?;
    let server = MockServer::start().await;
    let usage = json!({"prompt_tokens": 30, "completion_tokens": 7, "total_tokens": 37});
    respond(
        &server,
        "Generate a concise, commit-style title",
        1,
        ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {"content": json!({"answer": "Say done"}).to_string()}
            }],
            "usage": usage
        })),
    )
    .await;
    respond(&server, "Say done", 2, answer("Done.", &json!([]))).await;
    let json_out = fixture.file("summary.json");

    // Act
    let output = fixture
        .run(
            &server,
            &[
                "--prompt",
                "Say done",
                "--json-out",
                &json_out.to_string_lossy(),
            ],
        )
        .await?;

    // Assert
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let summary = summary(&json_out)?;
    assert_eq!(summary["answer"], "Done.");
    assert_eq!(summary["requests"][0]["unreported_responses"], 0);
    assert_eq!(summary["cost"]["incomplete"], false, "{summary}");
    assert_eq!(summary["cost"]["unreported_requests"], 0, "{summary}");
    // The total holds the turn's request and the title request.
    let turn_cost = summary["requests"][0]["cost_micro_usd"]
        .as_u64()
        .ok_or("the turn request should be priced")?;
    assert_eq!(
        summary["cost"]["charge_micro_usd"],
        turn_cost * 2,
        "{summary}"
    );

    Ok(())
}

#[tokio::test]
async fn failing_exports_are_reported_on_standard_error_and_leave_standard_output_unchanged()
-> TestResult {
    // Arrange
    let server = provider().await;
    let collector = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&collector)
        .await;
    let traces = format!("{}/v1/traces", collector.uri());

    // Act
    let healthy = Fixture::new()?.run(&server, &["--prompt", "Hello"]).await?;
    let failing = Fixture::new()?
        .run(&server, &["--prompt", "Hello", "--otlp-endpoint", &traces])
        .await?;

    // Assert
    let stderr = String::from_utf8_lossy(&failing.stderr);
    assert_eq!(healthy.status.code(), Some(0));
    assert_eq!(failing.status.code(), Some(0), "{stderr}");
    let failing_stdout = String::from_utf8_lossy(&failing.stdout);
    assert!(failing_stdout.contains("> Hello\n"));
    assert!(!failing_stdout.contains("Telemetry: "), "{failing_stdout}");
    assert!(!failing_stdout.contains("OTLP"), "{failing_stdout}");
    // A run writes a progress line only when its poll sees the line change,
    // so how many it writes, such as a short `Waiting for <model>`, depends
    // on timing; the transcript is what must stay the same.
    assert_eq!(
        transcript_lines(&failing.stdout),
        transcript_lines(&healthy.stdout),
        "{failing_stdout}"
    );
    let startup = format!(
        "Telemetry: exporting traces, metrics and logs to {}/v1/…",
        collector.uri()
    );
    assert_eq!(
        stderr.lines().filter(|line| *line == startup).count(),
        1,
        "{stderr}"
    );
    let notices = stderr
        .lines()
        .filter(|line| line.starts_with("Telemetry: ") && *line != startup)
        .collect::<Vec<_>>();
    for signal in ["logs", "metrics", "traces"] {
        let notice = format!("Telemetry: {signal} are not being exported (HTTP 404)");
        assert_eq!(
            notices.iter().filter(|line| **line == notice).count(),
            1,
            "{stderr}"
        );
    }
    let summary = stderr
        .lines()
        .find_map(|line| line.strip_prefix("OTLP export failed: "))
        .and_then(|line| line.split_once("; "))
        .map(|(failures, _)| failures)
        .ok_or_else(|| format!("no summary: {stderr}"))?;
    let summarized = summary
        .split(", ")
        .filter(|failure| !failure.starts_with("other SDK warnings"))
        .count();
    assert_eq!(notices.len(), summarized, "{stderr}");
    assert!(
        !stderr
            .lines()
            .filter(|line| *line != startup)
            .any(|line| line.contains(&collector.uri())),
        "{stderr}"
    );

    Ok(())
}

#[tokio::test]
async fn a_traces_url_without_siblings_is_stated_once_on_standard_error() -> TestResult {
    // Arrange
    let server = provider().await;
    let collector = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&collector)
        .await;
    let traces = format!("{}/otlp/traces?token=private-token", collector.uri());

    // Act
    let healthy = Fixture::new()?.run(&server, &["--prompt", "Hello"]).await?;
    let traces_only = Fixture::new()?
        .run(&server, &["--prompt", "Hello", "--otlp-endpoint", &traces])
        .await?;

    // Assert
    let stderr = String::from_utf8_lossy(&traces_only.stderr);
    assert_eq!(traces_only.status.code(), Some(0), "{stderr}");
    let startup = format!(
        "Telemetry: exporting traces only to {}/otlp/traces; logs and metrics need an endpoint \
         ending in /v1/traces",
        collector.uri()
    );
    assert_eq!(
        stderr.lines().filter(|line| *line == startup).count(),
        1,
        "{stderr}"
    );
    assert!(!stderr.contains("private-token"), "{stderr}");
    let stdout = String::from_utf8_lossy(&traces_only.stdout);
    assert!(!stdout.contains("Telemetry: "), "{stdout}");
    assert_eq!(
        transcript_lines(&traces_only.stdout),
        transcript_lines(&healthy.stdout),
        "{stdout}"
    );
    let requests = collector.received_requests().await.unwrap_or_default();
    assert!(
        requests
            .iter()
            .all(|request| request.url.path() == "/otlp/traces"),
        "{requests:?}"
    );

    Ok(())
}

#[tokio::test]
async fn a_run_without_a_summary_file_only_streams_its_session() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    let server = provider().await;

    // Act
    let output = fixture.run(&server, &["--prompt", "Hello"]).await?;

    // Assert
    assert_eq!(output.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&output.stdout).contains("> Hello\n"));
    assert!(std::fs::read_dir(fixture.root.path())?.all(|entry| {
        entry.is_ok_and(|entry| {
            entry
                .path()
                .extension()
                .is_none_or(|extension| extension != "json")
        })
    }));

    Ok(())
}
