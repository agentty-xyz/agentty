//! `agentty run`: one native harness session run without the terminal UI
//! against a scripted provider, its streamed transcript, exit codes, and
//! JSON summary.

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
const PROVIDER_ENV: [(&str, &str); 15] = [
    ("ANTHROPIC_API_KEY", ""),
    ("ANTHROPIC_BASE_URL", ""),
    ("DASHSCOPE_API_KEY", ""),
    ("DASHSCOPE_BASE_URL", ""),
    ("KIMI_API_KEY", ""),
    ("KIMI_BASE_URL", ""),
    ("MODEL_API_BASE_URL", ""),
    ("MODEL_API_KEY", ""),
    ("OPENAI_API_KEY", ""),
    ("OPENAI_BASE_URL", ""),
    ("OPENAI_COMPATIBLE_API_KEY", ""),
    ("OPENAI_COMPATIBLE_BASE_URL", "http://127.0.0.1:9/v1"),
    ("OPENAI_COMPATIBLE_CONTEXT_WINDOW", ""),
    ("OPENAI_COMPATIBLE_MAX_OUTPUT_TOKENS", ""),
    ("OPENAI_COMPATIBLE_MODEL", ""),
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

/// An isolated Agentty root, home, and Git project for one run, with only
/// Git on `PATH`: without agent CLIs, the focused review runs on the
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

    /// Returns a path inside the fixture for run inputs and outputs.
    fn file(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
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
            {"failure": null, "status": "completed"},
            {"failure": null, "status": "completed"}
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
    assert_eq!(summary["rejected_tool_calls"][0]["kind"], "ReadRejected");
    assert_eq!(summary["rejected_tool_calls"][0]["path"], "missing.txt");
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
        json!([{"failure": "auth", "status": "failed"}])
    );
    let cut_off_stdout = String::from_utf8_lossy(&cut_off.stdout);
    assert_eq!(cut_off.status.code(), Some(4), "{cut_off_stdout}");
    let overflow_summary = summary(&overflow_summary)?;
    assert_eq!(overflow_summary["outcome"], "incomplete");
    assert_eq!(overflow_summary["failure"], "context_overflow");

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
