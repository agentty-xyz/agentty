//! `ag-harness` models in `/model` and the sessions they run.

use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt, symlink};
use std::path::PathBuf;
use std::time::Duration;

use ag_session::{AgentKind, AgentModel};
use serde_json::json;
use testty::assertion;
use testty::journey::Journey;
use testty::proof::report::ProofReport;
use testty::region::Region;
use testty::step::Step;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::fixture::E2eResult;
use crate::common;
use crate::common::{FeatureTest, ReleaseGate, SettingsRow};

/// Answer the scripted provider returns after the write tool succeeds.
pub(super) const HARNESS_ANSWER: &str = "Created notes.txt through the harness.";
/// Answer the scripted provider returns to the resumed follow-up turn.
const FOLLOW_UP_ANSWER: &str = "The notes say harness.";
/// Project impact the scripted provider returns for focused review.
const REVIEW_IMPACT: &str = "Harness reviewed the notes.";
/// Local server endpoint nothing listens on, so a host's own Ollama never
/// joins a scenario's harness models.
pub(super) const NO_LOCAL_SERVER: &str = "http://127.0.0.1:9/v1";

/// Returns one terminal session answer, two thirds of whose prompt the
/// provider served from its cache.
pub(super) fn answer(text: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "choices": [{
            "finish_reason": "stop",
            "message": {"content": json!({"answer": text, "questions": []}).to_string()}
        }],
        "usage": {
            "prompt_tokens": 30,
            "completion_tokens": 7,
            "total_tokens": 37,
            "prompt_tokens_details": {"cached_tokens": 20}
        }
    }))
}

/// Scripts a provider that writes `notes.txt`, answers, then answers a
/// follow-up turn. The commit-message and focused-review utilities, whose
/// prompts repeat the session requests, get their own answers.
pub(super) async fn scripted_provider() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains(
            "Review the Git diff for display in a terminal UI.",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {"content": json!({
                    "candidate_decisions": [],
                    "project_impact": [REVIEW_IMPACT],
                    "suggestions": []
                }).to_string()}
            }]
        })))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains(
            "Generate the canonical session commit message",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {"content": json!({"answer": "Add harness notes"}).to_string()}
            }]
        })))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains("Summarize the notes"))
        .respond_with(answer(FOLLOW_UP_ANSWER))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains(r#""tool_call_id":"call-write""#))
        .respond_with(answer(HARNESS_ANSWER))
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
                    "content": null,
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
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12}
        })))
        .with_priority(3)
        .mount(&server)
        .await;

    server
}

#[tokio::test]
async fn test_harness_session_runs_with_a_provider_key() -> E2eResult {
    // Arrange
    let server = scripted_provider().await;

    // Act, Assert
    FeatureTest::new("harness_session")
        .with_git()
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
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());

                            assertion::match_text_in_region(frame, HARNESS_ANSWER, &full)
                        },
                    )
                    .capture_labeled("harness_answer", "Harness session answered")
                    // The commit message runs on the session's Harness model.
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());

                            assertion::match_text_in_region(frame, "[Commit] committed", &full)
                        },
                    )
                    .press_key("Enter")
                    .step(common::wait_for_prompt_composer())
                    .write_text("Summarize the notes")
                    .wait_for_text("Summarize the notes", 3000)
                    .press_key("Enter")
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());

                            assertion::match_text_in_region(frame, FOLLOW_UP_ANSWER, &full)
                        },
                    )
                    .capture_labeled("harness_follow_up", "Harness session resumed")
            },
            |frame, _report| {
                Box::pin(async move {
                    // Both answers were awaited above; later commit output can
                    // scroll them, so the final frame checks stable session
                    // facts.
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "(+1 -0)", &full);
                    assertion::assert_text_in_region(frame, "harness/muse-spark-1.3", &full);
                })
            },
        )
        .await?;

    let requests = server.received_requests().await.unwrap_or_default();
    let follow_up = requests
        .iter()
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .find(|body| body.contains("Summarize the notes"))
        .expect("the follow-up turn should reach the provider");
    assert!(follow_up.contains(HARNESS_ANSWER));
    // Only the durable harness history replays the earlier tool exchange;
    // Agentty's transcript fallback carries the answer text alone.
    assert!(follow_up.contains(r#""tool_call_id":"call-write""#));

    Ok(())
}

/// Answer the scripted provider returns after its invented tool call is
/// answered as unavailable.
const UNAVAILABLE_TOOL_ANSWER: &str = "Answered without the missing tool.";

/// Saved summary line of the turn whose invented tool call was unavailable.
const UNAVAILABLE_TOOL_FOOTER: &str = "─ Worked 0s · 1 tool · 1 failed (1 unavailable tool)";

/// Scripts a provider that first calls `read_file`, a tool the harness does
/// not have, then answers once the harness returns that call's result.
async fn unavailable_tool_provider() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains(r#""tool_call_id":"call-invented""#))
        .respond_with(answer(UNAVAILABLE_TOOL_ANSWER))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains("Inspect the notes"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "content": null,
                    "tool_calls": [{
                        "id": "call-invented",
                        "type": "function",
                        "function": {
                            "name": "read_file",
                            "arguments": json!({"file": "notes.txt"}).to_string()
                        }
                    }]
                }
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12}
        })))
        .with_priority(2)
        .mount(&server)
        .await;

    server
}

/// Partial answer every response to the long-report prompt gets to before
/// its output limit cuts it off.
const CUT_OFF_ANSWER: &str = "The report covers three sections. The first";

/// Scripts a provider whose every response to the long-report session turn
/// is cut off at its output limit, continuations included. Title generation,
/// which repeats the request, gets `404 Not Found`.
async fn cut_off_provider() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains("Write the long report"))
        .and(|request: &wiremock::Request| !is_title_request(request))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "length",
                "message": {"content": format!("{{\"answer\": \"{CUT_OFF_ANSWER}")}
            }],
            "usage": {"prompt_tokens": 30, "completion_tokens": 4_096, "total_tokens": 4_126}
        })))
        .mount(&server)
        .await;

    server
}

#[tokio::test]
async fn test_harness_session_keeps_an_answer_cut_off_at_the_output_limit() -> E2eResult {
    // Arrange
    let server = cut_off_provider().await;

    // Act, Assert
    FeatureTest::new("harness_cut_off_answer")
        .with_git()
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
                    .write_text("Write the long report")
                    .wait_for_text("Write the long report", 3000)
                    .press_key("Enter")
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());
                            assertion::match_text_in_region(frame, "[Incomplete Answer]", &full)?;
                            assertion::match_text_in_region(frame, CUT_OFF_ANSWER, &full)?;
                            for hidden in ["Working...", "Status:"] {
                                assertion::match_not_visible(frame, hidden)?;
                            }

                            Ok(())
                        },
                    )
                    .capture_labeled(
                        "harness_cut_off_answer",
                        "Harness session kept an answer cut off at the output limit",
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "[Incomplete Answer]", &full);
                    assertion::assert_text_in_region(frame, CUT_OFF_ANSWER, &full);
                    // The notice describes how the turn ran, so it precedes
                    // the partial answer it marks.
                    let text = frame.all_text();
                    assert!(text.find("[Incomplete Answer]") < text.rfind(CUT_OFF_ANSWER));
                })
            },
        )
        .await?;

    let continued = server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|request| {
            !is_title_request(request)
                && String::from_utf8_lossy(&request.body).contains("hit the output limit")
        })
        .count();
    assert_eq!(continued, 2, "the session turn should continue twice");

    Ok(())
}

/// Returns whether `request` asks the provider for a session title.
fn is_title_request(request: &wiremock::Request) -> bool {
    String::from_utf8_lossy(&request.body).contains(TITLE_PROMPT)
}

#[tokio::test]
async fn test_harness_session_continues_after_an_unavailable_tool_call() -> E2eResult {
    // Arrange
    let server = unavailable_tool_provider().await;

    // Act, Assert
    FeatureTest::new("harness_unavailable_tool")
        .with_git()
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
                    .write_text("Inspect the notes")
                    .wait_for_text("Inspect the notes", 3000)
                    .press_key("Enter")
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());
                            assertion::match_text_in_region(frame, UNAVAILABLE_TOOL_ANSWER, &full)?;
                            // The answer streams before the turn saves its
                            // footer, so wait for the finished turn.
                            assertion::match_text_in_region(frame, UNAVAILABLE_TOOL_FOOTER, &full)?;
                            for hidden in ["Working...", "Status:"] {
                                assertion::match_not_visible(frame, hidden)?;
                            }

                            Ok(())
                        },
                    )
                    .capture_labeled(
                        "harness_unavailable_tool_answer",
                        "Harness session answered after an unavailable tool",
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, UNAVAILABLE_TOOL_ANSWER, &full);
                    // The run's own tool rows count the unavailable call as
                    // failed in the turn's summary, above the answer.
                    assertion::assert_text_in_region(frame, UNAVAILABLE_TOOL_FOOTER, &full);
                    let text = frame.all_text();
                    assert!(
                        text.find(UNAVAILABLE_TOOL_FOOTER) < text.find(UNAVAILABLE_TOOL_ANSWER)
                    );
                })
            },
        )
        .await?;

    let requests = server.received_requests().await.unwrap_or_default();
    let answered = requests
        .iter()
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .find(|body| body.contains(r#""tool_call_id":"call-invented""#))
        .expect("the unavailable call's result should reach the provider");
    assert!(answered.contains("is not available in this turn"));

    Ok(())
}

#[tokio::test]
async fn test_harness_session_notes_a_temporary_provider_failure() -> E2eResult {
    // Arrange
    // A stream that closes after its first output fails at once and is never
    // sent again, while a transient status would first be retried.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"{\\\"answer\"}}]}\n\n",
            "text/event-stream",
        ))
        .mount(&server)
        .await;

    // Act, Assert
    FeatureTest::new("harness_temporary_failure")
        .with_git()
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
                    // A frame can show the end of the wrapped failure note
                    // before its first line is drawn, so wait until one frame
                    // shows both.
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());

                            assertion::match_text_in_region(frame, "(transport);", &full).and_then(
                                |()| {
                                    assertion::match_text_in_region(
                                        frame,
                                        "Harness turn failed",
                                        &full,
                                    )
                                },
                            )
                        },
                    )
                    .capture_labeled(
                        "harness_temporary_failure",
                        "Harness session noted a temporary provider failure",
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Harness turn failed", &full);
                    assertion::assert_text_in_region(frame, "(transport);", &full);
                })
            },
        )
        .await?;

    Ok(())
}

/// Answer the provider returns once its rate limit has reset.
const RATE_LIMIT_ANSWER: &str = "Answered after the rate limit reset.";

#[tokio::test]
async fn test_harness_session_waits_out_a_provider_rate_limit() -> E2eResult {
    // Arrange
    // The session turn's first request meets a rate limit that resets in
    // one second; the harness waits that long plus a margin of up to one
    // more, which the progress text rounds up to two.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(|request: &wiremock::Request| !is_title_request(request))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("Retry-After", "1")
                .set_body_string("Rate limit exceeded. Please retry shortly."),
        )
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(answer(RATE_LIMIT_ANSWER))
        .with_priority(2)
        .mount(&server)
        .await;

    // Act, Assert
    FeatureTest::new("harness_rate_limit_wait")
        .with_git()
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
                    .wait_for_text("Rate limited · retrying in 2s", 15000)
                    .capture_labeled(
                        "harness_rate_limit_wait",
                        "Harness session said it waits for a rate limit to reset",
                    )
                    .wait_for_text(RATE_LIMIT_ANSWER, 30000)
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, RATE_LIMIT_ANSWER, &full);
                    assertion::assert_not_visible(frame, "Harness turn failed");
                })
            },
        )
        .await?;

    let requests = server.received_requests().await.unwrap_or_default();
    let turn_requests = requests
        .iter()
        .filter(|request| !is_title_request(request))
        .count();
    assert_eq!(turn_requests, 2, "the rate-limited request is sent again");

    Ok(())
}

/// Returns a fresh directory where Agentty's Cargo cache fetch may run:
/// under the first of the test process's `TMPDIR`, `XDG_RUNTIME_DIR`,
/// `/run`, `/root`, and `HOME` whose every ancestor only root or the current
/// user can change and has no Cargo configuration or toolchain file, since a
/// shared `/tmp` does not qualify. CI runs this suite as root; the image
/// publication runs it as the image's unprivileged user, whose `HOME`
/// qualifies.
fn private_temporary_directory() -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let user = rustix::process::geteuid().as_raw();
    let is_private = |parent: &std::path::Path| {
        std::fs::canonicalize(parent).is_ok_and(|parent| {
            parent.ancestors().all(|ancestor| {
                let owned = std::fs::metadata(ancestor).is_ok_and(|metadata| {
                    (metadata.uid() == 0 || metadata.uid() == user) && metadata.mode() & 0o022 == 0
                });
                let configured = [
                    ".cargo/config.toml",
                    ".cargo/config",
                    "rust-toolchain.toml",
                    "rust-toolchain",
                ]
                .iter()
                .any(|name| ancestor.join(name).exists());

                owned && !configured
            })
        })
    };
    let parent = ["TMPDIR", "XDG_RUNTIME_DIR"]
        .iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .chain(["/run", "/root"].map(PathBuf::from))
        .chain(std::env::var_os("HOME").map(PathBuf::from))
        .find(|parent| is_private(parent) && tempfile::tempdir_in(parent).is_ok())
        .ok_or("no private temporary directory")?;

    Ok(tempfile::tempdir_in(parent)?)
}

/// Lockfile the Cargo cache scenario commits: one crates.io package.
const CARGO_LOCKFILE: &str = "version = 4\n\n[[package]]\nname = \"leaf\"\nversion = \
                              \"1.0.0\"\nsource = \
                              \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum \
                              = \"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\"\n";

#[tokio::test]
async fn test_harness_session_notes_when_caching_cargo_dependencies_fails() -> E2eResult {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(answer("Checked the build."))
        .mount(&server)
        .await;
    let temporary = private_temporary_directory()?;

    // Act, Assert
    FeatureTest::new("harness_cargo_cache_failure")
        .with_git()
        .env("TMPDIR", temporary.path().display().to_string())
        .env("OPENAI_COMPATIBLE_BASE_URL", NO_LOCAL_SERVER)
        .env("MODEL_API_KEY", "test-key")
        .env("MODEL_API_BASE_URL", server.uri())
        .setup(|env| {
            Box::pin(async move {
                // A Cargo that reports its version but fails every fetch.
                let cargo = env.stub_bin.join("cargo");
                std::fs::write(
                    &cargo,
                    "#!/bin/sh\nif [ \"$1\" = -V ]; then echo 'cargo 1.99.0'; exit 0; fi\nexit \
                     101\n",
                )?;
                std::fs::set_permissions(&cargo, std::fs::Permissions::from_mode(0o755))?;
                std::fs::write(env.workdir.join("Cargo.lock"), CARGO_LOCKFILE)?;
                for arguments in [
                    ["add", "Cargo.lock"].as_slice(),
                    ["commit", "-qm", "Lock dependencies"].as_slice(),
                ] {
                    let status = std::process::Command::new("git")
                        .args(arguments)
                        .current_dir(&env.workdir)
                        .status()?;
                    if !status.success() {
                        return Err(format!("git {arguments:?} failed").into());
                    }
                }

                Ok(())
            })
        })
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
                    .write_text("Check the build")
                    .wait_for_text("Check the build", 3000)
                    .press_key("Enter")
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());

                            assertion::match_text_in_region(
                                frame,
                                "Caching Cargo dependencies failed",
                                &full,
                            )
                        },
                    )
                    .capture_labeled(
                        "harness_cargo_cache_failure",
                        "Harness session noted that caching Cargo dependencies failed",
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(
                        frame,
                        "Caching Cargo dependencies failed",
                        &full,
                    );
                    assertion::assert_text_in_region(
                        frame,
                        "Caching Cargo dependencies in the background",
                        &full,
                    );
                })
            },
        )
        .await?;

    Ok(())
}

#[tokio::test]
async fn test_ag_harness_models_are_listed_without_provider_keys() -> E2eResult {
    // Arrange, Act, Assert
    // The shared scenario environment sets no provider key and no reachable
    // local model server.
    FeatureTest::new("harness_without_keys")
        .with_git()
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("a")
                    .wait_for_text("Stage locally first", 5000)
                    .capture_labeled("session_types", "Session types")
                    .press_key("Enter")
                    .step(common::wait_for_prompt_composer())
                    .capture_labeled("default_model", "New session on its agent CLI")
                    .compose(&open_model_picker())
                    .wait_for_text("muse-spark-1.3", 3000)
                    .capture_labeled("harness_models", "ag-harness models without keys")
                    // Rows: the no-local-models hint, then muse-spark-1.3.
                    .press_key("j")
                    .press_key("Enter")
                    .wait_for_text("Paste API Key", 3000)
                    .capture_labeled("api_key_prompt", "A keyless model asks for its key")
                    .press_key("Esc")
                    .step(common::wait_for_prompt_composer())
            },
            |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    let prompt = common::frame_from_capture(&report.captures[3])
                        .all_text()
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    assert!(prompt.contains("needs a Muse API key"), "{prompt}");
                    // Cancelling keeps the session on its agent CLI model.
                    assertion::assert_not_visible(frame, "Paste API Key");
                    assertion::assert_not_visible(frame, "harness/");
                    let session_types = common::frame_from_capture(&report.captures[0]);
                    assertion::assert_text_in_region(&session_types, "Draft", &full);
                    assertion::assert_not_visible(&session_types, "Harness");
                    let default_model = common::frame_from_capture(&report.captures[1]);
                    assertion::assert_not_visible(&default_model, "harness/");
                    let picker_text = common::frame_from_capture(&report.captures[2])
                        .all_text()
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    for row in [
                        "[local] no local models",
                        "[paid] muse-spark-1.3 Muse Spark model",
                        "[paid] kimi-k3 Latest Kimi model",
                    ] {
                        assert!(picker_text.contains(row), "{row} in {picker_text}");
                    }
                })
            },
        )
        .await
}

/// Returns a directory exposing only the host `git`, so a launch using it as
/// `PATH` has Harness as its sole backend.
///
/// It lives outside the fixture root, whose guard `.git` would otherwise make
/// the harness treat the executable as part of the worktree.
pub(super) fn git_only_path() -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let git_directory = tempfile::tempdir()?;
    let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|directory| directory.join("git"))
        .find(|path| path.is_file())
        .ok_or("git not found on PATH")?;
    symlink(real_git, git_directory.path().join("git"))?;

    Ok(git_directory)
}

#[tokio::test]
async fn test_harness_only_launch_starts_regular_sessions_on_harness() -> E2eResult {
    // Arrange
    let server = scripted_provider().await;
    let git_directory = git_only_path()?;

    // Act, Assert
    FeatureTest::new("harness_only")
        .with_git()
        .with_stub_only_path()
        // The focused review can finish within one poll of the answer; the
        // taller terminal keeps the answer visible above the review's output
        // so the first wait cannot miss it.
        .with_terminal_size(80, 40)
        .env("PATH", git_directory.path().to_string_lossy())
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
                    .capture_labeled("harness_only_types", "Session types run on the harness")
                    .press_key("Enter")
                    .step(common::wait_for_prompt_composer())
                    .write_text("Create notes")
                    .wait_for_text("Create notes", 3000)
                    .press_key("Enter")
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());

                            assertion::match_text_in_region(frame, HARNESS_ANSWER, &full)
                        },
                    )
                    // Without CLIs, focused review runs on the session's
                    // Harness model.
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());

                            assertion::match_text_in_region(frame, REVIEW_IMPACT, &full)
                        },
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "harness/muse-spark-1.3", &full);
                    assertion::assert_not_visible(frame, "Review assist unavailable");
                })
            },
        )
        .await
}

#[tokio::test]
async fn test_harness_session_runs_on_a_local_openai_compatible_server() -> E2eResult {
    // Arrange
    let server = scripted_provider().await;
    let git_directory = git_only_path()?;

    // Act, Assert
    FeatureTest::new("harness_local_model")
        .with_git()
        .with_stub_only_path()
        .env("PATH", git_directory.path().to_string_lossy())
        .env("DASHSCOPE_API_KEY", "")
        .env("KIMI_API_KEY", "")
        .env("MODEL_API_KEY", "")
        .env("OPENAI_API_KEY", "")
        .env("OPENAI_COMPATIBLE_BASE_URL", server.uri())
        .env("OPENAI_COMPATIBLE_MODEL", "qwen3:latest")
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("a")
                    .wait_for_text("Start immediately", 5000)
                    .press_key("Enter")
                    .step(common::wait_for_prompt_composer())
                    .write_text("Create notes")
                    .wait_for_text("Create notes", 3000)
                    .press_key("Enter")
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());

                            assertion::match_text_in_region(frame, HARNESS_ANSWER, &full)
                        },
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "harness/openai-compatible", &full);
                })
            },
        )
        .await?;

    let requests = server.received_requests().await.unwrap_or_default();
    let session_request = requests
        .iter()
        .find(|request| String::from_utf8_lossy(&request.body).contains("Create notes"))
        .ok_or("the session turn should reach the local server")?;
    assert!(!session_request.headers.contains_key("authorization"));
    assert!(String::from_utf8_lossy(&session_request.body).contains(r#""model":"qwen3:latest""#));

    Ok(())
}

/// Returns one streamed Responses API response completing with `items`.
fn responses_stream(items: &[serde_json::Value]) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(responses_events(items), "text/event-stream")
}

/// Formats one completed Responses stream of the output `items` as
/// server-sent events.
fn responses_events(items: &[serde_json::Value]) -> String {
    let mut events = items
        .iter()
        .map(|item| json!({"type": "response.output_item.done", "item": item}))
        .collect::<Vec<_>>();
    events.push(json!({
        "type": "response.completed",
        "response": {
            "id": "resp_e2e",
            "status": "completed",
            "usage": {"input_tokens": 30, "output_tokens": 7, "total_tokens": 37}
        }
    }));
    events.iter().fold(String::new(), |mut body, event| {
        let _ = write!(body, "data: {event}\n\n");

        body
    })
}

/// Returns one assistant message item carrying `output` as JSON text.
fn responses_message(output: &serde_json::Value) -> serde_json::Value {
    json!({
        "type": "message",
        "role": "assistant",
        "content": [{"type": "output_text", "text": output.to_string()}]
    })
}

/// Scripts an `OpenAI` Responses server that writes `notes.txt` and answers,
/// with the commit-message utility, whose prompt repeats the session
/// request, answered on its own.
async fn scripted_openai_provider() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .and(body_string_contains(
            "Generate the canonical session commit message",
        ))
        .respond_with(responses_stream(&[responses_message(
            &json!({"answer": "Add harness notes"}),
        )]))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .and(body_string_contains(r#""type":"function_call_output""#))
        .respond_with(responses_stream(&[responses_message(
            &json!({"answer": HARNESS_ANSWER, "questions": []}),
        )]))
        .with_priority(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .and(body_string_contains("Create notes"))
        .respond_with(responses_stream(&[
            json!({
                "type": "reasoning",
                "id": "rs_e2e",
                "summary": [],
                "encrypted_content": "gAAAA-e2e"
            }),
            json!({
                "type": "function_call",
                "call_id": "call-write",
                "name": "write",
                "arguments": json!({
                    "path": "notes.txt",
                    "patch": "--- /dev/null\n+++ b/notes.txt\n@@ -0,0 +1 @@\n+harness\n"
                })
                .to_string()
            }),
        ]))
        .with_priority(3)
        .mount(&server)
        .await;

    server
}

#[tokio::test]
async fn test_harness_session_runs_on_openai_with_an_api_key() -> E2eResult {
    // Arrange
    let server = scripted_openai_provider().await;
    let git_directory = git_only_path()?;

    // Act, Assert
    FeatureTest::new("harness_openai_model")
        .with_git()
        .with_stub_only_path()
        .env("PATH", git_directory.path().to_string_lossy())
        .env("DASHSCOPE_API_KEY", "")
        .env("KIMI_API_KEY", "")
        .env("MODEL_API_KEY", "")
        .env("OPENAI_COMPATIBLE_BASE_URL", NO_LOCAL_SERVER)
        .env("OPENAI_COMPATIBLE_MODEL", "")
        .env("OPENAI_API_KEY", "test-openai-key")
        .env("OPENAI_BASE_URL", format!("{}/v1", server.uri()))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("a")
                    .wait_for_text("Start immediately", 5000)
                    .press_key("Enter")
                    .step(common::wait_for_prompt_composer())
                    .write_text("Create notes")
                    .wait_for_text("Create notes", 3000)
                    .press_key("Enter")
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());

                            assertion::match_text_in_region(frame, HARNESS_ANSWER, &full)
                        },
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "harness/gpt-6.1-sol", &full);
                })
            },
        )
        .await?;

    let requests = server.received_requests().await.unwrap_or_default();
    let tool_result_request = requests
        .iter()
        .find(|request| {
            String::from_utf8_lossy(&request.body).contains(r#""type":"function_call_output""#)
        })
        .ok_or("the write result should reach the OpenAI server")?;
    let body = String::from_utf8_lossy(&tool_result_request.body);
    assert_eq!(
        tool_result_request
            .headers
            .get("authorization")
            .map(wiremock::http::HeaderValue::as_bytes),
        Some(b"Bearer test-openai-key".as_slice())
    );
    assert!(body.contains(r#""model":"gpt-6.1-sol""#));
    assert!(body.contains(r#""encrypted_content":"gAAAA-e2e""#));
    assert!(body.contains(r#""store":false"#));

    Ok(())
}

/// Prompt of the encrypted-reasoning scenario.
const REASONING_PROMPT: &str = "Create reasoned notes";
/// Summary of the encrypted reasoning the gated `OpenAI` provider returns.
const REASONING_SUMMARY: &str = "Planning the notes file.";

/// Serves the `OpenAI` Responses API on a local port and returns its base
/// URL.
///
/// The session turn's first request gets a write call with encrypted,
/// summarized reasoning; the request carrying its result is held until
/// `gate` is released, so the turn's live output stays on screen. The
/// commit-message utility gets its own answer and every other request
/// `404 Not Found`.
fn gated_openai_provider(gate: ReleaseGate) -> std::io::Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let gate = gate.clone();
            std::thread::spawn(move || serve_gated_openai(stream, &gate));
        }
    });

    Ok(format!("http://{address}/v1"))
}

/// Answers one provider connection for [`gated_openai_provider`].
fn serve_gated_openai(mut stream: TcpStream, gate: &ReleaseGate) {
    let Some(body) = read_request_body(&mut stream) else {
        return;
    };
    let items = if body.contains("Generate the canonical session commit message") {
        vec![responses_message(&json!({"answer": "Add harness notes"}))]
    } else if body.contains(r#""type":"function_call_output""#) {
        // A scenario that never opens the gate sees the request fail.
        if !gate.wait_blocking(Duration::from_secs(60)) {
            return;
        }

        vec![responses_message(
            &json!({"answer": HARNESS_ANSWER, "questions": []}),
        )]
    } else if body.contains(REASONING_PROMPT) {
        vec![
            json!({
                "type": "reasoning",
                "id": "rs_e2e",
                "summary": [{"type": "summary_text", "text": REASONING_SUMMARY}],
                "encrypted_content": "gAAAA-e2e"
            }),
            json!({
                "type": "function_call",
                "call_id": "call-write",
                "name": "write",
                "arguments": json!({
                    "path": "notes.txt",
                    "patch": "--- /dev/null\n+++ b/notes.txt\n@@ -0,0 +1 @@\n+harness\n"
                })
                .to_string()
            }),
        ]
    } else {
        let _ = stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");

        return;
    };
    let _ = stream.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
    );
    let _ = stream.write_all(responses_events(&items).as_bytes());
}

#[tokio::test]
async fn test_harness_session_shows_reasoning_summaries_without_encrypted_items() -> E2eResult {
    // Arrange
    let gate = ReleaseGate::new()?;
    let server = gated_openai_provider(gate.clone())?;
    let git_directory = git_only_path()?;

    // Act, Assert
    FeatureTest::new("harness_openai_reasoning")
        .with_git()
        .with_stub_only_path()
        .env("PATH", git_directory.path().to_string_lossy())
        .env("DASHSCOPE_API_KEY", "")
        .env("KIMI_API_KEY", "")
        .env("MODEL_API_KEY", "")
        .env("OPENAI_COMPATIBLE_BASE_URL", NO_LOCAL_SERVER)
        .env("OPENAI_COMPATIBLE_MODEL", "")
        .env("OPENAI_API_KEY", "test-openai-key")
        .env("OPENAI_BASE_URL", server)
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("a")
                    .wait_for_text("Start immediately", 5000)
                    .press_key("Enter")
                    .step(common::wait_for_prompt_composer())
                    .write_text(REASONING_PROMPT)
                    .wait_for_text(REASONING_PROMPT, 3000)
                    .press_key("Enter")
                    // The provider holds the request after the write call,
                    // so the turn's live output, reasoning included, stays
                    // on screen.
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());

                            assertion::match_text_in_region(frame, REASONING_SUMMARY, &full)
                        },
                    )
                    .wait_for_stable_frame(500, 10000)
                    .eventually(
                        Duration::from_secs(1),
                        Duration::from_millis(100),
                        |frame| assertion::match_not_visible(frame, "encrypted_content"),
                    )
                    .compose(&gate.release())
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());

                            assertion::match_text_in_region(frame, HARNESS_ANSWER, &full)
                        },
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    assertion::assert_not_visible(frame, "encrypted_content");
                })
            },
        )
        .await
}

/// Returns one streamed Anthropic Messages response of the whole content
/// `blocks`, stopped for `stop_reason`.
fn messages_stream(blocks: &[serde_json::Value], stop_reason: &str) -> ResponseTemplate {
    let mut events = vec![json!({
        "type": "message_start",
        "message": {
            "id": "msg_e2e",
            "model": "claude-haiku-5-5",
            "content": [],
            "usage": {"input_tokens": 30, "output_tokens": 1}
        }
    })];
    for (index, block) in blocks.iter().enumerate() {
        let (started, deltas) = match block["type"].as_str() {
            Some("thinking") => (
                json!({"type": "thinking", "thinking": "", "signature": ""}),
                vec![
                    json!({"type": "thinking_delta", "thinking": block["thinking"]}),
                    json!({"type": "signature_delta", "signature": block["signature"]}),
                ],
            ),
            Some("tool_use") => (
                json!({"type": "tool_use", "id": block["id"], "name": block["name"], "input": {}}),
                vec![json!({
                    "type": "input_json_delta",
                    "partial_json": block["input"].to_string()
                })],
            ),
            _ => (
                json!({"type": "text", "text": ""}),
                vec![json!({"type": "text_delta", "text": block["text"]})],
            ),
        };
        events
            .push(json!({"type": "content_block_start", "index": index, "content_block": started}));
        events.extend(
            deltas.into_iter().map(
                |delta| json!({"type": "content_block_delta", "index": index, "delta": delta}),
            ),
        );
        events.push(json!({"type": "content_block_stop", "index": index}));
    }
    events.push(json!({
        "type": "message_delta",
        "delta": {"stop_reason": stop_reason},
        "usage": {"output_tokens": 7}
    }));
    events.push(json!({"type": "message_stop"}));
    let body = events.iter().fold(String::new(), |mut body, event| {
        let kind = event["type"].as_str().unwrap_or_default();
        let _ = write!(body, "event: {kind}\ndata: {event}\n\n");

        body
    });

    ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
}

/// Returns one text block carrying `output` as JSON text.
fn messages_text(output: &serde_json::Value) -> serde_json::Value {
    json!({"type": "text", "text": output.to_string()})
}

/// Scripts an Anthropic Messages server that thinks, writes `notes.txt`, and
/// answers, with the commit-message utility, whose prompt repeats the
/// session request, answered on its own.
async fn scripted_claude_provider() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_string_contains(
            "Generate the canonical session commit message",
        ))
        .respond_with(messages_stream(
            &[messages_text(&json!({"answer": "Add harness notes"}))],
            "end_turn",
        ))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_string_contains(r#""type":"tool_result""#))
        .respond_with(messages_stream(
            &[messages_text(
                &json!({"answer": HARNESS_ANSWER, "questions": []}),
            )],
            "end_turn",
        ))
        .with_priority(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_string_contains("Create notes"))
        .respond_with(messages_stream(
            &[
                json!({
                    "type": "thinking",
                    "thinking": "The notes file is missing.",
                    "signature": "sig-e2e"
                }),
                json!({
                    "type": "tool_use",
                    "id": "toolu-write",
                    "name": "write",
                    "input": {
                        "path": "notes.txt",
                        "patch": "--- /dev/null\n+++ b/notes.txt\n@@ -0,0 +1 @@\n+harness\n"
                    }
                }),
            ],
            "tool_use",
        ))
        .with_priority(3)
        .mount(&server)
        .await;

    server
}

#[tokio::test]
async fn test_harness_session_runs_on_claude_with_an_api_key() -> E2eResult {
    // Arrange
    let server = scripted_claude_provider().await;
    let git_directory = git_only_path()?;

    // Act, Assert
    FeatureTest::new("harness_claude_model")
        .with_git()
        .with_stub_only_path()
        .env("PATH", git_directory.path().to_string_lossy())
        .env("DASHSCOPE_API_KEY", "")
        .env("KIMI_API_KEY", "")
        .env("MODEL_API_KEY", "")
        .env("OPENAI_API_KEY", "")
        .env("OPENAI_COMPATIBLE_BASE_URL", NO_LOCAL_SERVER)
        .env("OPENAI_COMPATIBLE_MODEL", "")
        .env("ANTHROPIC_API_KEY", "test-claude-key")
        // The API origin, as Anthropic's SDKs read it; the agent turn tests
        // cover the versioned form.
        .env("ANTHROPIC_BASE_URL", server.uri())
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("a")
                    .wait_for_text("Start immediately", 5000)
                    .press_key("Enter")
                    // The only ready model is the first Claude one, the
                    // standard-priced Sonnet.
                    .wait_for_text("harness/claude-sonnet-5-5", 5000)
                    .compose(&open_model_picker_on(AgentModel::ClaudeHaiku55))
                    .capture_labeled("claude_rows", "Claude models in the harness list")
                    .press_key("Enter")
                    .wait_for_text("harness/claude-haiku-5-5", 3000)
                    .write_text("Create notes")
                    .wait_for_text("Create notes", 3000)
                    .press_key("Enter")
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());

                            assertion::match_text_in_region(frame, HARNESS_ANSWER, &full)
                        },
                    )
            },
            |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "harness/claude-haiku-5-5", &full);
                    let picker_frame = common::frame_from_capture(&report.captures[0]);
                    crate::selection::assert_selected_label(
                        &picker_frame,
                        AgentModel::ClaudeHaiku55.as_str(),
                        None,
                    );
                    // Rows pad labels into a column, so compare words.
                    let picker_text = picker_frame
                        .all_text()
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    // Claude rows read like the `claude` agent's, without
                    // the key an unconfigured provider needs.
                    for row in [
                        "[paid] gpt-6.1-sol Near-Astra Codex model",
                        "[paid] claude-fable-5-2 Claude Fable model",
                        "[paid] claude-opus-5-5 Latest Claude Opus model",
                        "[paid] claude-sonnet-5-5 Balanced Claude model",
                        "[paid] claude-haiku-5-5 Fast Claude model",
                    ] {
                        assert!(picker_text.contains(row), "{row} in {picker_text}");
                    }
                    assert!(!picker_text.contains("OPENAI_API_KEY"), "{picker_text}");
                })
            },
        )
        .await?;

    let requests = server.received_requests().await.unwrap_or_default();
    let tool_result_request = requests
        .iter()
        .find(|request| String::from_utf8_lossy(&request.body).contains(r#""type":"tool_result""#))
        .ok_or("the write result should reach the Anthropic server")?;
    let body = String::from_utf8_lossy(&tool_result_request.body);
    assert_eq!(
        tool_result_request
            .headers
            .get("x-api-key")
            .map(wiremock::http::HeaderValue::as_bytes),
        Some(b"test-claude-key".as_slice())
    );
    assert!(!tool_result_request.headers.contains_key("authorization"));
    assert!(body.contains(r#""model":"claude-haiku-5-5""#));
    // 30% of Claude's 128,000-token output limit, well inside its context.
    assert!(body.contains(r#""max_tokens":38400"#));
    assert!(body.contains(r#""tool_use_id":"toolu-write""#));
    assert!(body.contains(r#""signature":"sig-e2e""#));

    Ok(())
}

#[tokio::test]
async fn test_harness_fast_model_lists_claude_on_both_backends() -> E2eResult {
    // Arrange, Act, Assert
    // The stub agent CLIs stay on `PATH`, so Claude Code offers its models
    // beside the harness rows the Anthropic key makes ready.
    FeatureTest::new("harness_claude_fast_model")
        .with_git()
        .with_stub_only_path()
        .with_terminal_size(120, 60)
        .env("CHATGPT_AUTH_FILE", "")
        .env("DASHSCOPE_API_KEY", "")
        .env("KIMI_API_KEY", "")
        .env("MODEL_API_KEY", "")
        .env("OPENAI_API_KEY", "")
        .env("OPENAI_COMPATIBLE_BASE_URL", NO_LOCAL_SERVER)
        .env("OPENAI_COMPATIBLE_MODEL", "")
        .env("ANTHROPIC_API_KEY", "test-claude-key")
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .compose(&common::switch_to_tab("Settings"))
                    .compose(&open_fast_model_selector())
                    .wait_for_text("harness/claude-haiku-5-5 · cheap", 3000)
                    .wait_for_stable_frame(300, 3000)
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    // Claude Code runs on its own login; the harness rows run
                    // on the Anthropic key and name their price class.
                    assertion::assert_text_in_region(frame, "claude/claude-haiku-5-5", &full);
                    assertion::assert_text_in_region(
                        frame,
                        "harness/claude-sonnet-5-5 · standard",
                        &full,
                    );
                    assertion::assert_text_in_region(
                        frame,
                        "harness/claude-haiku-5-5 · cheap",
                        &full,
                    );
                })
            },
        )
        .await
}

/// Serves Ollama's native listing beside the scripted chat endpoint:
/// tool-calling `qwen3:latest`, loaded with a 32,768-token window, and
/// `gemma:latest`, which cannot call tools.
async fn local_ollama() -> MockServer {
    let server = scripted_provider().await;
    Mock::given(method("GET"))
        .and(path("/api/tags"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"models": [
            {
                "name": "qwen3:latest",
                "details": {"context_length": 40960},
                "capabilities": ["completion", "tools"]
            },
            {
                "name": "gemma:latest",
                "details": {"context_length": 8192},
                "capabilities": ["completion"]
            }
        ]})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/ps"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "models": [{"name": "qwen3:latest", "context_length": 32768}]
        })))
        .mount(&server)
        .await;

    server
}

/// Opens the in-chat `/model` picker on the `ag-harness` model list.
fn open_model_picker() -> Journey {
    Journey::new("open_harness_model_picker")
        .with_description("Type /model, choose ag-harness, and open its model list")
        .step(Step::press_key("/"))
        .step(Step::write_text("model"))
        .step(Step::wait_for_text("Slash Command", 3000))
        .step(Step::press_key("Enter"))
        .step(Step::wait_for_text("ag-harness", 3000))
        // `ag-harness` closes the agent list, so step back from its top.
        .step(Step::press_key("k"))
        .step(Step::press_key("Enter"))
        .step(Step::wait_for_text("/model Model", 3000))
}

/// Opens the `/model` harness list and moves its cursor to the hosted
/// `model`, in a scenario that serves no local models.
fn open_model_picker_on(model: AgentModel) -> Journey {
    let mut journey = open_model_picker();
    journey.name = format!("open_harness_model_picker_on_{}", model.as_str());
    journey = journey.with_description(format!(
        "Open the ag-harness model list and move to {}",
        model.as_str()
    ));
    for _ in 0..steps_back_to_hosted_row(model) {
        journey = journey.step(Step::press_key("k"));
    }

    journey
        .step(Step::wait_for_text(model.as_str(), 3000))
        .step(Step::wait_for_stable_frame(200, 3000))
}

/// Returns how many `k` presses move the harness list's cursor from its top
/// row, the no-local-models hint, to the hosted `model`, or zero for a model
/// the harness does not list.
///
/// `k` wraps from the top row to the last, and the hosted rows follow the
/// hint in [`AgentKind::models`] order, so the model at `position` sits
/// `len - position` presses back.
fn steps_back_to_hosted_row(model: AgentModel) -> usize {
    let models = AgentKind::Harness.models();

    models
        .iter()
        .position(|listed| *listed == model)
        .map_or(0, |position| models.len() - position)
}

/// Switches a new session from its agent CLI to the harness Muse model, the
/// second row after the no-local-models hint.
pub(super) fn switch_to_harness_muse_model() -> Journey {
    let mut journey = open_model_picker();
    journey.name = "switch_to_harness_muse_model".to_string();

    journey
        .with_description("Switch the session to ag-harness muse-spark-1.3 through /model")
        .step(Step::wait_for_text("muse-spark-1.3", 3000))
        .step(Step::press_key("j"))
        .step(Step::press_key("Enter"))
        .step(Step::wait_for_text("harness/muse-spark-1.3", 3000))
}

/// Asserts the picker badges local and paid rows, describes paid rows like
/// every other agent's models without what they still need, and that `Enter`
/// on a model without tool calls explains why it cannot run.
fn assert_picker_captures(report: &ProofReport, full: Region) {
    // Rows pad labels into a column, so compare words.
    let picker_text = common::frame_from_capture(&report.captures[0])
        .all_text()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    for row in [
        "[local] qwen3:latest runs 32k ctx · Ollama",
        "[local] gemma:latest no tool calls · Ollama",
        "[paid] muse-spark-1.3 Muse Spark model",
        "[paid] muse-spark-1.3-contributor Cheap Muse Spark tier",
        "[paid] kimi-k3 Latest Kimi model",
        "[paid] qwen3.8-flash Cheap Qwen model",
        "[paid] chatgpt/gpt-6.1-sol GPT-6.1 Sol billed",
    ] {
        assert!(picker_text.contains(row), "{row} in {picker_text}");
    }
    assert!(!picker_text.contains("needs"), "{picker_text}");
    let gemma = common::frame_from_capture(&report.captures[1]);
    assertion::assert_text_in_region(&gemma, "does not support tool calls", &full);
}

#[tokio::test]
async fn test_harness_model_picker_switches_between_local_and_paid_models() -> E2eResult {
    // Arrange
    let ollama = local_ollama().await;
    let paid = MockServer::start().await;
    let git_directory = git_only_path()?;

    // Act, Assert
    FeatureTest::new("harness_model_picker")
        .with_git()
        .with_stub_only_path()
        .env("PATH", git_directory.path().to_string_lossy())
        .env("DASHSCOPE_API_KEY", "")
        .env("CHATGPT_AUTH_FILE", "")
        .env("KIMI_API_KEY", "")
        .env("OPENAI_API_KEY", "")
        .env("MODEL_API_KEY", "test-key")
        .env("MODEL_API_BASE_URL", paid.uri())
        .env("OPENAI_COMPATIBLE_BASE_URL", ollama.uri())
        .env("OPENAI_COMPATIBLE_MODEL", "")
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("a")
                    .wait_for_text("Start immediately", 5000)
                    .press_key("Enter")
                    // A paid key is set, yet new sessions start on the free
                    // local model.
                    .wait_for_text("harness/openai-compatible/qwen3:latest", 5000)
                    .compose(&open_model_picker())
                    .wait_for_text("chatgpt/gpt-6.1-sol", 3000)
                    .capture_labeled("harness_model_picker", "Local and paid harness models")
                    // Rows: qwen3, gemma, muse-spark-1.3, kimi-k3, ...
                    .press_key("j")
                    .press_key("Enter")
                    .wait_for_text("does not support tool calls", 3000)
                    .capture_labeled("gemma_not_selectable", "A model without tools explains why")
                    .compose(&open_model_picker())
                    .press_key("j")
                    .press_key("j")
                    .press_key("Enter")
                    .wait_for_text("harness/muse-spark-1.3", 3000)
                    .compose(&open_model_picker())
                    .press_key("Enter")
                    .wait_for_text("harness/openai-compatible/qwen3:latest", 3000)
                    .write_text("Create notes")
                    .wait_for_text("Create notes", 3000)
                    .press_key("Enter")
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());

                            assertion::match_text_in_region(frame, HARNESS_ANSWER, &full)
                        },
                    )
            },
            |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(
                        frame,
                        "harness/openai-compatible/qwen3:latest",
                        &full,
                    );
                    assert_picker_captures(report, full);
                })
            },
        )
        .await?;

    let chat_requests = ollama
        .received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|request| request.url.path() == "/chat/completions")
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect::<Vec<_>>();
    assert!(
        chat_requests
            .iter()
            .any(|body| body.contains("Create notes"))
    );
    assert!(
        chat_requests
            .iter()
            .all(|body| body.contains(r#""model":"qwen3:latest""#))
    );
    assert!(
        paid.received_requests()
            .await
            .unwrap_or_default()
            .is_empty(),
        "the paid provider must never be called"
    );

    Ok(())
}

#[tokio::test]
async fn test_harness_model_picker_tells_a_reported_window_from_the_assumed_default() -> E2eResult {
    // Arrange: a server other than Ollama whose models listing states the
    // window of one model only, beside a gateway id longer than every other
    // label, which leaves the least room for the row's detail.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [
            {"id": "large-model", "context_length": 1_048_576},
            {"id": "plain-model"},
            {"id": "vendor/long-model-name-preview"}
        ]})))
        .mount(&server)
        .await;
    let git_directory = git_only_path()?;

    // Act, Assert
    FeatureTest::new("harness_model_window_source")
        .with_git()
        .with_stub_only_path()
        .env("PATH", git_directory.path().to_string_lossy())
        .env("OPENAI_COMPATIBLE_BASE_URL", server.uri())
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("a")
                    .wait_for_text("Start immediately", 5000)
                    .press_key("Enter")
                    .wait_for_text("harness/openai-compatible/large-model", 5000)
                    .compose(&open_model_picker())
                    .wait_for_text("plain-model", 3000)
            },
            |frame, _report| {
                Box::pin(async move {
                    // Rows pad labels into a column, so compare words. The
                    // window leads the detail, so the 80-column picker cuts
                    // only the server name short.
                    let picker_text = frame
                        .all_text()
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    for row in [
                        "[local] large-model runs 1M ctx · OpenAI",
                        "[local] plain-model assumes 32k ctx · OpenAI",
                        "[local] vendor/long-model-name-preview assumes 32k ctx · OpenAI",
                    ] {
                        assert!(picker_text.contains(row), "{row} in {picker_text}");
                    }
                })
            },
        )
        .await
}

#[tokio::test]
async fn test_harness_model_picker_marks_kimi_ready_with_only_an_api_key() -> E2eResult {
    // Arrange
    let ollama = local_ollama().await;
    let git_directory = git_only_path()?;

    // Act, Assert
    FeatureTest::new("harness_kimi_default_endpoint")
        .with_git()
        .with_stub_only_path()
        .env("PATH", git_directory.path().to_string_lossy())
        .env("DASHSCOPE_API_KEY", "")
        .env("CHATGPT_AUTH_FILE", "")
        // Kimi has a default endpoint, so a blank base URL needs nothing.
        .env("KIMI_API_KEY", "test-key")
        .env("KIMI_BASE_URL", "")
        .env("OPENAI_API_KEY", "")
        .env("MODEL_API_KEY", "")
        .env("OPENAI_COMPATIBLE_BASE_URL", ollama.uri())
        .env("OPENAI_COMPATIBLE_MODEL", "")
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("a")
                    .wait_for_text("Start immediately", 5000)
                    .press_key("Enter")
                    .wait_for_text("harness/openai-compatible/qwen3:latest", 5000)
                    .compose(&open_model_picker())
                    .wait_for_text("kimi-k3", 3000)
                    .capture_labeled("kimi_row", "Kimi listed with the harness models")
                    // Rows: qwen3, gemma, two Muse models, then kimi-k3.
                    .press_key("j")
                    .press_key("j")
                    .press_key("j")
                    .press_key("j")
                    .press_key("Enter")
                    .wait_for_text("harness/kimi-k3", 3000)
            },
            |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "harness/kimi-k3", &full);
                    assertion::assert_not_visible(frame, "KIMI_BASE_URL");
                    let picker_text = common::frame_from_capture(&report.captures[0])
                        .all_text()
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    assert!(
                        picker_text.contains("[paid] kimi-k3 Latest Kimi model"),
                        "{picker_text}"
                    );
                })
            },
        )
        .await?;

    Ok(())
}

#[tokio::test]
async fn test_harness_model_picker_saves_a_pasted_api_key() -> E2eResult {
    // Arrange
    let muse = MockServer::start().await;
    let kimi = scripted_provider().await;
    let git_directory = git_only_path()?;
    let agentty_root = std::sync::Arc::new(std::sync::Mutex::new(None));
    let setup_root = std::sync::Arc::clone(&agentty_root);

    // Act, Assert
    FeatureTest::new("harness_api_key_entry")
        .with_git()
        .with_stub_only_path()
        .env("PATH", git_directory.path().to_string_lossy())
        .env("ANTHROPIC_API_KEY", "")
        .env("DASHSCOPE_API_KEY", "")
        .env("CHATGPT_AUTH_FILE", "")
        .env("KIMI_API_KEY", "")
        .env("KIMI_BASE_URL", kimi.uri())
        .env("OPENAI_API_KEY", "")
        .env("MODEL_API_KEY", "test-key")
        .env("MODEL_API_BASE_URL", muse.uri())
        .env("OPENAI_COMPATIBLE_BASE_URL", NO_LOCAL_SERVER)
        .env("OPENAI_COMPATIBLE_MODEL", "")
        .setup(move |env| {
            *setup_root.lock().expect("root lock") = Some(env.agentty_root.clone());

            Box::pin(async { Ok(()) })
        })
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("a")
                    .wait_for_text("Start immediately", 5000)
                    .press_key("Enter")
                    .wait_for_text("harness/muse-spark-1.3", 5000)
                    .compose(&open_model_picker())
                    .wait_for_text("kimi-k3", 3000)
                    // Rows: the local hint, muse-spark-1.3, its contributor
                    // tier, then kimi-k3.
                    .press_key("j")
                    .press_key("j")
                    .press_key("j")
                    .press_key("Enter")
                    .wait_for_text("Paste API Key", 3000)
                    .write_text("sk-kimi-e2e")
                    .wait_for_text("•••••••••••", 3000)
                    .capture_labeled("api_key_masked", "The pasted key stays masked")
                    .press_key("Enter")
                    .wait_for_text("Saved your Kimi API key", 3000)
                    .press_key("Enter")
                    .wait_for_text("harness/kimi-k3", 3000)
                    .write_text("Create notes")
                    .wait_for_text("Create notes", 3000)
                    .press_key("Enter")
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());

                            assertion::match_text_in_region(frame, HARNESS_ANSWER, &full)
                        },
                    )
            },
            move |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "harness/kimi-k3", &full);
                    let masked = common::frame_from_capture(&report.captures[0]).all_text();
                    assert!(!masked.contains("sk-kimi-e2e"), "{masked}");
                    let root = agentty_root
                        .lock()
                        .expect("root lock")
                        .clone()
                        .expect("setup records the data directory");
                    let key_file = root.join("auth/api_keys.json");
                    let stored: serde_json::Value =
                        serde_json::from_slice(&std::fs::read(&key_file).expect("API key file"))
                            .expect("API key JSON");
                    assert_eq!(stored["providers"]["kimi"]["api_key"], "sk-kimi-e2e");
                    // The exported Muse key is imported on the first listing.
                    assert_eq!(stored["providers"]["muse"]["api_key"], "test-key");
                    let mode = std::fs::metadata(&key_file)
                        .expect("API key file metadata")
                        .permissions()
                        .mode();
                    assert_eq!(mode & 0o777, 0o600);
                })
            },
        )
        .await?;

    let kimi_requests = kimi.received_requests().await.unwrap_or_default();
    assert!(!kimi_requests.is_empty());
    assert!(kimi_requests.iter().all(|request| {
        request
            .headers
            .get("authorization")
            .is_some_and(|value| value == "Bearer sk-kimi-e2e")
    }));

    Ok(())
}

#[tokio::test]
async fn test_harness_model_picker_runs_deepseek_after_saving_its_key() -> E2eResult {
    // Arrange, Act, Assert
    run_pasted_key_pick(PastedKeyPick {
        api_key: "sk-deepseek-e2e",
        api_key_env: "DEEPSEEK_API_KEY",
        base_url_env: "DEEPSEEK_BASE_URL",
        feature: "harness_deepseek_key_entry",
        model: AgentModel::DeepSeekFlash,
        provider: "deepseek",
        provider_name: "DeepSeek",
        rows: &[
            "[paid] deepseek-v4-pro DeepSeek V4 Pro",
            "[paid] deepseek-flash DeepSeek V4.1 Flash",
        ],
    })
    .await
}

#[tokio::test]
async fn test_harness_model_picker_runs_hy4_flash_after_saving_its_key() -> E2eResult {
    // Arrange, Act, Assert
    run_pasted_key_pick(PastedKeyPick {
        api_key: "sk-tokenhub-e2e",
        api_key_env: "TOKENHUB_API_KEY",
        base_url_env: "TOKENHUB_BASE_URL",
        feature: "harness_tencent_key_entry",
        model: AgentModel::Hy4Flash,
        provider: "tencent",
        provider_name: "Tencent TokenHub",
        rows: &[
            "[paid] glm-5.3 GLM 5.3, Z.ai's",
            "[paid] glm-5.3-flash GLM 5.3 Flash",
            "[paid] MiniMax-M3.1-Flash MiniMax M3.1 Flash",
            "[paid] hy4-flash Hy4 flash",
        ],
    })
    .await
}

#[tokio::test]
async fn test_harness_model_picker_runs_gemini_4_neon_after_saving_its_key() -> E2eResult {
    // Arrange, Act, Assert
    // The harness serves Antigravity's Gemini 4 Neon under the same id, so
    // the pick must run through the Gemini API, not the Antigravity CLI.
    run_pasted_key_pick(PastedKeyPick {
        api_key: "sk-gemini-e2e",
        api_key_env: "GEMINI_API_KEY",
        base_url_env: "GEMINI_BASE_URL",
        feature: "harness_gemini_key_entry",
        model: AgentModel::Gemini4Neon,
        provider: "gemini",
        provider_name: "Google AI Studio",
        // The list scrolls with its cursor, so Gemini 4 Carbon, the row
        // after the picked one, stays below the visible rows.
        rows: &[
            "[paid] hy4-flash Hy4 flash",
            "[paid] gemini-4-neon Gemini 4 Neon model",
        ],
    })
    .await
}

/// A hosted harness model picked in `/model` without its provider's key,
/// whose pasted key then runs a turn against a scripted Chat Completions
/// provider.
#[derive(Clone, Copy)]
struct PastedKeyPick {
    /// Key pasted into the popup.
    api_key: &'static str,
    /// Variable the provider imports its key from, left blank.
    api_key_env: &'static str,
    /// Variable pointing the provider at the scripted server.
    base_url_env: &'static str,
    /// `FeatureTest` name of the scenario.
    feature: &'static str,
    /// Picked hosted model.
    model: AgentModel,
    /// Provider id the key file stores the key under.
    provider: &'static str,
    /// Provider name the saved-key notice shows.
    provider_name: &'static str,
    /// Picker rows, as words, the capture on the picked row shows.
    rows: &'static [&'static str],
}

/// Starts a session on the Muse default, picks `pick.model` in `/model`,
/// pastes its key, runs a turn on it, and checks the listed rows, the
/// stored key, and that every provider request carried the key.
async fn run_pasted_key_pick(pick: PastedKeyPick) -> E2eResult {
    let muse = MockServer::start().await;
    let server = scripted_provider().await;
    let git_directory = git_only_path()?;
    let agentty_root = std::sync::Arc::new(std::sync::Mutex::new(None));
    let setup_root = std::sync::Arc::clone(&agentty_root);
    let picked_label = format!("harness/{}", pick.model.as_str());
    let pick_journey = pick_model_with_a_pasted_key(&pick);

    FeatureTest::new(pick.feature)
        .with_git()
        .with_stub_only_path()
        .env("PATH", git_directory.path().to_string_lossy())
        .env("ANTHROPIC_API_KEY", "")
        .env("DASHSCOPE_API_KEY", "")
        .env("CHATGPT_AUTH_FILE", "")
        .env(pick.api_key_env, "")
        .env(pick.base_url_env, server.uri())
        .env("KIMI_API_KEY", "")
        .env("OPENAI_API_KEY", "")
        .env("MODEL_API_KEY", "test-key")
        .env("MODEL_API_BASE_URL", muse.uri())
        .env("OPENAI_COMPATIBLE_BASE_URL", NO_LOCAL_SERVER)
        .env("OPENAI_COMPATIBLE_MODEL", "")
        .setup(move |env| {
            if let Ok(mut root) = setup_root.lock() {
                *root = Some(env.agentty_root.clone());
            }

            Box::pin(async { Ok(()) })
        })
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("a")
                    .wait_for_text("Start immediately", 5000)
                    .press_key("Enter")
                    // Without the provider's key, new sessions keep the Muse
                    // default.
                    .wait_for_text("harness/muse-spark-1.3", 5000)
                    .compose(&pick_journey)
                    .write_text("Create notes")
                    .wait_for_text("Create notes", 3000)
                    .press_key("Enter")
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());

                            assertion::match_text_in_region(frame, HARNESS_ANSWER, &full)
                        },
                    )
            },
            move |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, &picked_label, &full);
                    let picker_frame = common::frame_from_capture(&report.captures[0]);
                    crate::selection::assert_selected_label(
                        &picker_frame,
                        pick.model.as_str(),
                        None,
                    );
                    let picker_text = picker_frame
                        .all_text()
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    for row in pick.rows {
                        assert!(picker_text.contains(row), "{row} in {picker_text}");
                    }
                    let stored_key = agentty_root
                        .lock()
                        .ok()
                        .and_then(|root| root.clone())
                        .and_then(|root| std::fs::read(root.join("auth/api_keys.json")).ok())
                        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                        .and_then(|stored| {
                            stored["providers"][pick.provider]["api_key"]
                                .as_str()
                                .map(str::to_string)
                        });
                    assert_eq!(stored_key.as_deref(), Some(pick.api_key));
                })
            },
        )
        .await?;

    assert_requests_carry_the_pasted_key(&server, pick).await;

    Ok(())
}

/// Asserts every request to `server` carries the pasted key and the turn ran
/// on `pick.model`.
async fn assert_requests_carry_the_pasted_key(server: &MockServer, pick: PastedKeyPick) {
    let requests = server.received_requests().await.unwrap_or_default();
    let bearer = format!("Bearer {}", pick.api_key);
    let model_field = format!(r#""model":"{}""#, pick.model.as_str());
    assert!(!requests.is_empty());
    assert!(requests.iter().all(|request| {
        request
            .headers
            .get("authorization")
            .is_some_and(|value| value == bearer.as_str())
    }));
    assert!(
        requests
            .iter()
            .any(|request| String::from_utf8_lossy(&request.body).contains(&model_field))
    );
}

/// Moves the harness list's cursor to `pick.model`, captures its rows, and
/// pastes its missing key.
fn pick_model_with_a_pasted_key(pick: &PastedKeyPick) -> Journey {
    let model = pick.model.as_str();
    let mut journey = open_model_picker_on(pick.model);
    journey.name = format!("pick_{model}_with_a_pasted_key");

    journey
        .with_description(format!("Pick {model} in /model and paste its API key"))
        .step(Step::capture_labeled(
            format!("{}_rows", pick.provider),
            format!("{} listed with the harness models", pick.provider_name),
        ))
        .step(Step::press_key("Enter"))
        .step(Step::wait_for_text("Paste API Key", 3000))
        .step(Step::write_text(pick.api_key))
        .step(Step::wait_for_text("•••••••••••", 3000))
        .step(Step::press_key("Enter"))
        .step(Step::wait_for_text(
            format!("Saved your {} API key", pick.provider_name),
            3000,
        ))
        .step(Step::press_key("Enter"))
        .step(Step::wait_for_text(format!("harness/{model}"), 3000))
}

/// Commit message the cheap Qwen model writes.
const CHEAP_COMMIT_TITLE: &str = "Add notes with a cheap model";

/// Scripts a Qwen endpoint answering utility prompts: the commit message,
/// and any other utility, such as the session title, with a short answer.
async fn cheap_qwen_provider() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains(
            "Generate the canonical session commit message",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {"content": json!({"answer": CHEAP_COMMIT_TITLE}).to_string()}
            }]
        })))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(answer("Harness notes"))
        .with_priority(2)
        .mount(&server)
        .await;

    server
}

/// Opens the Default Fast Model selector on the Settings tab.
fn open_fast_model_selector() -> Journey {
    let mut journey = common::move_to_settings_row(SettingsRow::DefaultFastModel);
    journey.name = "open_fast_model_selector".to_string();

    journey
        .with_description("Open the Default Fast Model selector in Settings")
        .step(Step::press_key("Enter"))
        .step(Step::wait_for_text("Select model", 3000))
}

#[tokio::test]
async fn test_harness_fast_model_writes_commit_messages_on_a_cheap_model() -> E2eResult {
    // Arrange
    let muse = scripted_provider().await;
    let qwen = cheap_qwen_provider().await;
    let git_directory = git_only_path()?;

    // Act, Assert
    FeatureTest::new("harness_cheap_fast_model")
        .with_git()
        .with_stub_only_path()
        .env("PATH", git_directory.path().to_string_lossy())
        .env("DASHSCOPE_API_KEY", "test-key")
        .env("DASHSCOPE_BASE_URL", qwen.uri())
        .env("KIMI_API_KEY", "")
        .env("OPENAI_API_KEY", "")
        .env("MODEL_API_KEY", "test-key")
        .env("MODEL_API_BASE_URL", muse.uri())
        .env("OPENAI_COMPATIBLE_BASE_URL", NO_LOCAL_SERVER)
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .compose(&common::switch_to_tab("Settings"))
                    .compose(&open_fast_model_selector())
                    .wait_for_text("harness/qwen3.8-flash · cheap", 3000)
                    .capture_labeled("fast_model_choices", "Ready harness models by price")
                    // Choices: muse-spark-1.3, its contributor tier,
                    // qwen3.8-max, qwen-plus, then qwen3.8-flash.
                    .press_key("j")
                    .press_key("j")
                    .press_key("j")
                    .press_key("j")
                    .press_key("Enter")
                    .wait_for_text("Select reasoning level", 3000)
                    .press_key("Enter")
                    .wait_for_text("harness/qwen3.8-flash [", 3000)
                    .compose(&common::switch_to_tab_reverse("Sessions"))
                    .press_key("a")
                    .wait_for_text("Start immediately", 5000)
                    .press_key("Enter")
                    .wait_for_text("harness/muse-spark-1.3", 5000)
                    .write_text("Create notes")
                    .wait_for_text("Create notes", 3000)
                    .press_key("Enter")
                    // The cheap model's commit message titles the session.
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());

                            assertion::match_text_in_region(frame, CHEAP_COMMIT_TITLE, &full)
                        },
                    )
            },
            |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "harness/muse-spark-1.3", &full);
                    let choices = common::frame_from_capture(&report.captures[0]).all_text();
                    for label in [
                        "harness/muse-spark-1.3 · standard",
                        // The dropdown truncates this longer label.
                        "harness/muse-spark-1.3-contributor",
                        "harness/qwen-plus · cheap",
                        "harness/qwen3.8-flash · cheap",
                        "harness/qwen3.7-flash · cheap",
                    ] {
                        assert!(choices.contains(label), "{label} in {choices}");
                    }
                })
            },
        )
        .await?;

    let bodies = |requests: Vec<wiremock::Request>| {
        requests
            .into_iter()
            .map(|request| String::from_utf8_lossy(&request.body).into_owned())
            .collect::<Vec<_>>()
    };
    let qwen_bodies = bodies(qwen.received_requests().await.unwrap_or_default());
    let muse_bodies = bodies(muse.received_requests().await.unwrap_or_default());
    let commit_prompt = "Generate the canonical session commit message";
    // The session turn ran on Muse, and its commit message on the cheap
    // Qwen model.
    assert!(muse_bodies.iter().any(|body| body.contains("Create notes")));
    assert!(!muse_bodies.iter().any(|body| body.contains(commit_prompt)));
    let commit_request = qwen_bodies
        .iter()
        .find(|body| body.contains(commit_prompt))
        .ok_or("the commit message should run on the cheap model")?;
    assert!(commit_request.contains(r#""model":"qwen3.8-flash""#));

    Ok(())
}

/// `ChatGPT` authorization server whose token endpoint grants a plan
/// credential for `user@example.com`.
async fn chatgpt_token_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "access",
            "expires_in": 3600,
            "id_token": "header.eyJlbWFpbCI6InVzZXJAZXhhbXBsZS5jb20ifQ.signature",
            "refresh_token": "refresh",
            "scope": "openid chatgpt.tokens.use.direct",
            "token_type": "Bearer"
        })))
        .mount(&server)
        .await;

    server
}

/// Installs `open` and `xdg-open` stand-ins into `directory` that approve
/// the sign-in like a user: they request the loopback callback with the
/// URL's `state`, using only Bash built-ins because `PATH` holds no tools.
fn install_approving_browser(directory: &std::path::Path) -> std::io::Result<()> {
    let script = concat!(
        "#!/bin/bash\n",
        "url=\"$1\"\n",
        "state=\"${url#*&state=}\"; state=\"${state%%&*}\"\n",
        "port=\"${url#*127.0.0.1%3A}\"; port=\"${port%%%2F*}\"\n",
        "exec 3<>\"/dev/tcp/127.0.0.1/$port\" || exit 1\n",
        "printf 'GET /auth/callback?state=%s&code=c&client_id=oaiapp_test HTTP/1.1\\r\\n",
        "host: 127.0.0.1\\r\\n\\r\\n' \"$state\" >&3\n",
        "while read -r -u 3 line; do :; done\n",
    );
    for name in ["open", "xdg-open"] {
        let browser = directory.join(name);
        std::fs::write(&browser, script)?;
        std::fs::set_permissions(&browser, std::fs::Permissions::from_mode(0o750))?;
    }

    Ok(())
}

#[tokio::test]
async fn test_harness_model_picker_signs_in_with_chatgpt() -> E2eResult {
    // Arrange
    let auth_server = chatgpt_token_server().await;
    let paid = MockServer::start().await;
    let git_directory = git_only_path()?;
    install_approving_browser(git_directory.path())?;
    let auth_directory = tempfile::tempdir()?;
    let auth_file = auth_directory.path().join("chatgpt.json");

    // Act, Assert
    FeatureTest::new("harness_chatgpt_sign_in")
        .with_git()
        .with_stub_only_path()
        .env("PATH", git_directory.path().to_string_lossy())
        .env("CHATGPT_AUTH_FILE", auth_file.to_string_lossy())
        .env("CHATGPT_AUTH_URL", auth_server.uri())
        .env("DASHSCOPE_API_KEY", "")
        .env("KIMI_API_KEY", "")
        .env("OPENAI_API_KEY", "")
        .env("MODEL_API_KEY", "test-key")
        .env("MODEL_API_BASE_URL", paid.uri())
        .env("OPENAI_COMPATIBLE_BASE_URL", NO_LOCAL_SERVER)
        .env("OPENAI_COMPATIBLE_MODEL", "")
        .run(
            |scenario| {
                let scenario = scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("a")
                    .wait_for_text("Start immediately", 5000)
                    .press_key("Enter")
                    .wait_for_text("harness/muse-spark-1.3", 5000)
                    .compose(&open_model_picker())
                    .wait_for_text("chatgpt/gpt-6.1-sol", 3000);
                // Rows: the no-local-models hint, two Muse, two Kimi, and
                // four Qwen models precede `chatgpt/gpt-6.1-sol`.
                (0..9)
                    .fold(scenario, |scenario, _| scenario.press_key("j"))
                    .press_key("Enter")
                    .wait_for_text("Sign in with ChatGPT", 3000)
                    .capture_labeled("chatgpt_sign_in", "ChatGPT sign-in popup")
                    .press_key("Enter")
                    .wait_for_text("Signed in as user@example.com", 15000)
                    .capture_labeled("chatgpt_signed_in", "ChatGPT sign-in succeeded")
                    .press_key("Enter")
                    .wait_for_text("harness/chatgpt/gpt-6.1-sol", 5000)
            },
            |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "harness/chatgpt/gpt-6.1-sol", &full);
                    let popup = common::frame_from_capture(&report.captures[0]).all_text();
                    assert!(popup.contains("Use your ChatGPT plan for"), "{popup}");
                    assert!(popup.contains("Enter: Sign in"), "{popup}");
                })
            },
        )
        .await?;

    assert!(
        auth_file.is_file(),
        "the sign-in should store the credential"
    );
    assert!(
        paid.received_requests()
            .await
            .unwrap_or_default()
            .is_empty(),
        "the paid provider must never be called"
    );

    Ok(())
}

/// Prompt of the streamed-answer scenario.
const STREAM_PROMPT: &str = "Stream a reply";
/// Reasoning the gated provider streams before its answer.
const STREAM_REASONING: &str = "Planning the reply.";
/// Answer text the gated provider streams before its gate opens.
const STREAM_ANSWER_HEAD: &str = "Streaming part one";
/// Answer text the gated provider streams after its gate opens.
const STREAM_ANSWER_TAIL: &str = " and part two.";
/// Heading of the title-generation prompt, which repeats the session request.
pub(super) const TITLE_PROMPT: &str = "Generate a concise, commit-style title";

/// Serves Chat Completions on a local port and returns its base URL.
///
/// The session turn streams its reasoning and the first part of its answer,
/// then holds the response open until `gate` is released before streaming
/// the rest. Every other request, such as title generation, gets
/// `404 Not Found`.
fn gated_stream_provider(gate: ReleaseGate) -> std::io::Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let gate = gate.clone();
            std::thread::spawn(move || serve_gated_stream(stream, &gate));
        }
    });

    Ok(format!("http://{address}"))
}

/// Answers one provider connection for [`gated_stream_provider`].
fn serve_gated_stream(mut stream: TcpStream, gate: &ReleaseGate) {
    let Some(body) = read_request_body(&mut stream) else {
        return;
    };
    if !body.contains(STREAM_PROMPT) || body.contains(TITLE_PROMPT) {
        let _ = stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");

        return;
    }
    let answer = json!({
        "answer": format!("{STREAM_ANSWER_HEAD}{STREAM_ANSWER_TAIL}"),
        "questions": []
    })
    .to_string();
    let (head, tail) = answer.split_at(answer.find(STREAM_ANSWER_TAIL).unwrap_or_default());
    let finished = json!({
        "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 30, "completion_tokens": 7, "total_tokens": 37}
    });
    let _ = stream.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
    );
    let _ = stream.write_all(
        sse_chunks(&[
            json!({"choices": [{"index": 0, "delta": {"reasoning_content": STREAM_REASONING}}]}),
            json!({"choices": [{"index": 0, "delta": {"content": head}}]}),
        ])
        .as_bytes(),
    );
    // A scenario that never opens the gate sees the stream end unfinished.
    if !gate.wait_blocking(Duration::from_secs(60)) {
        return;
    }
    let _ = stream.write_all(
        sse_chunks(&[
            json!({"choices": [{"index": 0, "delta": {"content": tail}}]}),
            finished,
        ])
        .as_bytes(),
    );
    let _ = stream.write_all(b"data: [DONE]\n\n");
}

/// Formats `chunks` as server-sent events.
fn sse_chunks(chunks: &[serde_json::Value]) -> String {
    chunks.iter().fold(String::new(), |mut events, chunk| {
        let _ = write!(events, "data: {chunk}\n\n");

        events
    })
}

/// Reads one HTTP request from `stream` and returns its body, or `None`
/// when the connection closes first.
pub(super) fn read_request_body(stream: &mut TcpStream) -> Option<String> {
    let mut request = Vec::new();
    let mut chunk = [0; 8192];
    let header_end = loop {
        if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            break end + 4;
        }
        let read = stream.read(&mut chunk).ok().filter(|read| *read > 0)?;
        request.extend_from_slice(&chunk[..read]);
    };
    let headers = String::from_utf8_lossy(&request[..header_end]).to_ascii_lowercase();
    let length = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|length| length.trim().parse::<usize>().ok())
        .unwrap_or_default();
    while request.len() < header_end + length {
        let read = stream.read(&mut chunk).ok().filter(|read| *read > 0)?;
        request.extend_from_slice(&chunk[..read]);
    }

    Some(String::from_utf8_lossy(&request[header_end..]).into_owned())
}

#[tokio::test]
async fn test_harness_session_streams_its_answer_before_the_turn_completes() -> E2eResult {
    // Arrange
    let gate = ReleaseGate::new()?;
    let server = gated_stream_provider(gate.clone())?;

    // Act, Assert
    FeatureTest::new("harness_streaming")
        .with_git()
        .env("OPENAI_COMPATIBLE_BASE_URL", NO_LOCAL_SERVER)
        .env("MODEL_API_KEY", "test-key")
        .env("MODEL_API_BASE_URL", server)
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
                    .write_text(STREAM_PROMPT)
                    .wait_for_text(STREAM_PROMPT, 3000)
                    .press_key("Enter")
                    // The provider holds the rest of its answer until the
                    // gate opens, so this frame is mid-stream.
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());
                            assertion::match_text_in_region(frame, STREAM_REASONING, &full)?;
                            assertion::match_text_in_region(frame, STREAM_ANSWER_HEAD, &full)?;

                            assertion::match_not_visible(frame, STREAM_ANSWER_TAIL.trim())
                        },
                    )
                    .capture_labeled(
                        "harness_streaming_partial",
                        "The answer streams before the turn completes",
                    )
                    .compose(&gate.release())
                    // The persisted answer replaces the stream, whose
                    // reasoning is never stored.
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());
                            assertion::match_text_in_region(
                                frame,
                                &format!("{STREAM_ANSWER_HEAD}{STREAM_ANSWER_TAIL}"),
                                &full,
                            )?;

                            assertion::match_not_visible(frame, STREAM_REASONING)
                        },
                    )
                    .wait_for_stable_frame(500, 10000)
                    .capture_labeled(
                        "harness_streaming_answer",
                        "The persisted answer replaces the stream",
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    assertion::assert_match_count(frame, STREAM_ANSWER_TAIL.trim(), 1);
                    assertion::assert_not_visible(frame, STREAM_REASONING);
                })
            },
        )
        .await
}

/// Prompt of the live-timeline scenario's session turn.
const TIMELINE_PROMPT: &str = "Add beta to the notes";
/// Narration of the live-timeline turn's first step.
const TIMELINE_EXPLORE_NARRATION: &str = "Checking the notes first.";
/// Narration of the live-timeline turn's second step.
const TIMELINE_EDIT_NARRATION: &str = "Adding beta below alpha.";
/// Start of the answer the live-timeline turn streams before it is held.
const TIMELINE_ANSWER_HEAD: &str = "Added beta";
/// Rest of the live-timeline turn's answer, streamed once released.
const TIMELINE_ANSWER_TAIL: &str = " to the notes.";

/// Serves Chat Completions on a local port for the live-timeline turn and
/// returns its base URL.
///
/// The first response narrates and reads and searches the notes; the second
/// narrates, sends a patch that does not apply, rereads one line, and sends
/// one that does; the third streams the start of the answer and holds the
/// rest until `gate` is released. Every other request gets `404 Not Found`.
fn live_timeline_provider(gate: ReleaseGate) -> std::io::Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let gate = gate.clone();
            std::thread::spawn(move || serve_live_timeline(stream, &gate));
        }
    });

    Ok(format!("http://{address}"))
}

/// Answers one provider connection for [`live_timeline_provider`].
fn serve_live_timeline(mut stream: TcpStream, gate: &ReleaseGate) {
    let Some(body) = read_request_body(&mut stream) else {
        return;
    };
    if !body.contains(TIMELINE_PROMPT) || body.contains(TITLE_PROMPT) {
        let _ = stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");

        return;
    }
    if body.contains(r#""tool_call_id":"call-edit""#) {
        serve_held_timeline_answer(stream, gate);

        return;
    }
    let (narration, calls) = if body.contains(r#""tool_call_id":"call-read""#) {
        (
            TIMELINE_EDIT_NARRATION,
            vec![
                tool_call(
                    "call-bad-edit",
                    "write",
                    &json!({
                        "path": "notes.txt",
                        "patch": "--- a/notes.txt\n+++ b/notes.txt\n@@ -1 +1,2 @@\n gamma\n+beta\n"
                    }),
                ),
                tool_call(
                    "call-reread",
                    "read",
                    &json!({"action": "file", "path": "notes.txt", "offset": 1, "limit": 1}),
                ),
                tool_call(
                    "call-edit",
                    "write",
                    &json!({
                        "path": "notes.txt",
                        "patch": "--- a/notes.txt\n+++ b/notes.txt\n@@ -1 +1,2 @@\n alpha\n+beta\n"
                    }),
                ),
            ],
        )
    } else {
        (
            TIMELINE_EXPLORE_NARRATION,
            vec![
                tool_call(
                    "call-read",
                    "read",
                    &json!({"action": "file", "path": "notes.txt"}),
                ),
                tool_call(
                    "call-search",
                    "read",
                    &json!({"action": "search", "query": "alpha"}),
                ),
            ],
        )
    };
    let response = json!({
        "choices": [{
            "finish_reason": "tool_calls",
            "message": {"content": narration, "tool_calls": calls}
        }],
        "usage": {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12}
    })
    .to_string();
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: \
         close\r\n\r\n{response}",
        response.len()
    );
}

/// Returns one Chat Completions tool call of `name` with `arguments`.
fn tool_call(id: &str, name: &str, arguments: &serde_json::Value) -> serde_json::Value {
    json!({
        "id": id,
        "type": "function",
        "function": {"name": name, "arguments": arguments.to_string()}
    })
}

/// Streams the start of the live-timeline answer, holds until `gate` is
/// released, then streams the rest.
fn serve_held_timeline_answer(mut stream: TcpStream, gate: &ReleaseGate) {
    let answer = json!({
        "answer": format!("{TIMELINE_ANSWER_HEAD}{TIMELINE_ANSWER_TAIL}"),
        "questions": []
    })
    .to_string();
    let (head, tail) = answer.split_at(answer.find(TIMELINE_ANSWER_TAIL).unwrap_or_default());
    let _ = stream.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
    );
    let _ = stream.write_all(
        sse_chunks(&[json!({"choices": [{"index": 0, "delta": {"content": head}}]})]).as_bytes(),
    );
    if !gate.wait_blocking(Duration::from_secs(60)) {
        return;
    }
    let _ = stream.write_all(
        sse_chunks(&[
            json!({"choices": [{"index": 0, "delta": {"content": tail}}]}),
            json!({
                "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 30, "completion_tokens": 7, "total_tokens": 37}
            }),
        ])
        .as_bytes(),
    );
    let _ = stream.write_all(b"data: [DONE]\n\n");
}

/// Commits `notes.txt` reading `alpha` to the scenario repository.
fn commit_notes(workdir: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::write(workdir.join("notes.txt"), "alpha\n")?;
    for arguments in [&["add", "notes.txt"][..], &["commit", "-m", "add notes"]] {
        let status = std::process::Command::new("git")
            .args(arguments)
            .current_dir(workdir)
            .status()?;
        if !status.success() {
            return Err(format!("git {} failed", arguments.join(" ")).into());
        }
    }

    Ok(())
}

#[tokio::test]
async fn test_harness_session_shows_a_live_timeline_while_the_turn_runs() -> E2eResult {
    // Arrange
    let gate = ReleaseGate::new()?;
    let server = live_timeline_provider(gate.clone())?;

    // Act, Assert
    FeatureTest::new("harness_live_timeline")
        .with_git()
        .with_terminal_size(120, 36)
        .env("OPENAI_COMPATIBLE_BASE_URL", NO_LOCAL_SERVER)
        .env("MODEL_API_KEY", "test-key")
        .env("MODEL_API_BASE_URL", server)
        .setup(|env| Box::pin(async move { commit_notes(&env.workdir) }))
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
                    .write_text(TIMELINE_PROMPT)
                    .wait_for_text(TIMELINE_PROMPT, 3000)
                    .press_key("Enter")
                    // The provider holds the rest of its answer until the
                    // gate opens, so this frame shows the running turn.
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());
                            assertion::match_text_in_region(frame, TIMELINE_ANSWER_HEAD, &full)?;

                            assertion::match_text_in_region(frame, "step 3", &full)
                        },
                    )
                    .capture_labeled(
                        "harness_live_timeline_running",
                        "The running turn shows its steps and a compact call block",
                    )
                    .compose(&gate.release())
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());
                            assertion::match_text_in_region(
                                frame,
                                &format!("{TIMELINE_ANSWER_HEAD}{TIMELINE_ANSWER_TAIL}"),
                                &full,
                            )?;

                            assertion::match_not_visible(frame, "  ·  step 3")
                        },
                    )
                    .capture_labeled(
                        "harness_live_timeline_answer",
                        "The saved answer replaces the timeline",
                    )
            },
            |frame, report| {
                Box::pin(async move {
                    assert_live_timeline_report(frame, report);
                })
            },
        )
        .await
}

/// Checks the held turn's narration steps, its call totals with only the
/// last finished call, and the status line, and that the saved answer
/// replaces them.
fn assert_live_timeline_report(frame: &testty::frame::TerminalFrame, report: &ProofReport) {
    let running = common::frame_from_capture(&report.captures[0]);
    let full = Region::full(running.cols(), running.rows());
    for text in [
        "• Checking the notes first.",
        "• Adding beta below alpha.",
        "• Added beta",
        "5 tools · 1 failed · 2 edits · 2 reads · 1 search",
        "✓ Edit      notes.txt",
        "+1 −0",
    ] {
        assertion::assert_text_in_region(&running, text, &full);
    }
    let text = running.all_text();
    // The held turn waits for the model's next response; the pinned clock
    // keeps both timers at zero, and the turn's usage readout fills the
    // status line's right slot.
    let status_row = text
        .lines()
        .find(|line| line.contains("  ·  step 3"))
        .map(str::trim);
    assert_eq!(
        status_row,
        Some(
            "⠋ Working  ·  Waiting for muse-spark-1.3 0s  ·  step 3  ·  turn 0s                 \
             ↑20 ↓4 · ctx ▱▱▱▱▱ 0% · <$0.01 turn"
        )
    );
    assert!(text.find("Checking the notes") < text.find("Adding beta below"));
    assert!(text.find("5 tools") < text.find("✓ Edit"));
    // Only the last finished call shows; the rejected edit is only counted.
    for hidden in ["✗ Edit", "rejected", "read notes.txt", "Working..."] {
        assert!(!text.contains(hidden), "{hidden}");
    }

    let full = Region::full(frame.cols(), frame.rows());
    assertion::assert_text_in_region(
        frame,
        &format!("{TIMELINE_ANSWER_HEAD}{TIMELINE_ANSWER_TAIL}"),
        &full,
    );
    for hidden in [
        "• Checking the notes first.",
        "✓ Edit      notes.txt",
        "step 3",
    ] {
        assertion::assert_not_visible(frame, hidden);
    }
    // The finished turn's summary replaces the timeline above the answer.
    let summary = [
        "2 steps · 5 tools · 0s",
        "Edited    ✓ notes.txt",
        "+1 −0",
        "Failed    ✓ edit to notes.txt rejected",
        "retried after re-reading",
        "Explored  2 reads · 1 search",
        "─ Worked 0s · 2 steps · 5 tools · 1 failed (1 rejected edit), all recovered ─",
        TIMELINE_ANSWER_HEAD,
    ];
    for text in summary {
        assertion::assert_text_in_region(frame, text, &full);
    }
    let text = frame.all_text();
    let positions = summary.map(|label| text.find(label));
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
}

/// Session turns the compaction scenario runs; the earlier, longer turns
/// fill the small window's history.
const COMPACTION_TURNS: usize = 5;
/// Leading turns whose answers are long.
const LONG_ANSWER_TURNS: usize = 3;
/// Start of the notice the session shows once its earlier turns are
/// summarized, which names the session's model next.
const COMPACTION_NOTICE: &str = "[Context] Summarized earlier turns with";

/// Returns the answer to compaction scenario turn `number`, ending in a
/// marker that stays visible below a long answer.
///
/// A long answer is sized so that two of them stay below the small window's
/// compaction threshold and three exceed it, so the session compacts once,
/// before turn 4. That holds from 432 through 794 filler repeats of 12
/// bytes; 580 leaves about 5,100 bytes of history on either side of the
/// threshold (three long answers above it, two below it). A few counts in
/// that range, such as 480, fail only because the terminal wraps the
/// marker. Crossing on a
/// whole long turn, not on a short one, keeps the
/// scenario independent of the exact size of the tool definitions and system
/// prompt, which differ between platforms and change with them.
fn compaction_answer(number: usize) -> String {
    let filler = if number <= LONG_ANSWER_TURNS {
        "long answer ".repeat(580)
    } else {
        String::new()
    };

    format!("{filler}Answer {number} done.")
}

/// Scripts a local OpenAI-compatible server that runs `qwen3:latest` with a
/// 18,432-token window, answers each numbered question, and writes the
/// summary that compacts the session's earlier turns.
async fn small_window_provider() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"id": "qwen3:latest", "max_model_len": 18432}]
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains("Conversation source to summarize"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {"content": json!({
                    "context": "Earlier questions were answered at length.",
                    "decisions": [],
                    "state": "Answering the next question."
                }).to_string()}
            }]
        })))
        .with_priority(1)
        .mount(&server)
        .await;
    // Later questions win over the earlier ones their requests replay.
    for number in 1..=COMPACTION_TURNS {
        let priority = u8::try_from(2 + COMPACTION_TURNS - number).unwrap_or(u8::MAX);
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(body_string_contains(format!("Question {number}")))
            .respond_with(answer(&compaction_answer(number)))
            .with_priority(priority)
            .mount(&server)
            .await;
    }

    server
}

#[tokio::test]
async fn test_harness_session_notes_when_it_compacts_its_context() -> E2eResult {
    // Arrange
    let server = small_window_provider().await;
    let git_directory = git_only_path()?;

    // Act, Assert
    FeatureTest::new("harness_context_compaction")
        .with_git()
        // Wide enough to keep the notice on one line.
        .with_terminal_size(160, 40)
        .with_stub_only_path()
        .env("PATH", git_directory.path().to_string_lossy())
        .env("DASHSCOPE_API_KEY", "")
        .env("KIMI_API_KEY", "")
        .env("MODEL_API_KEY", "")
        .env("OPENAI_API_KEY", "")
        .env("OPENAI_COMPATIBLE_BASE_URL", server.uri())
        .env("OPENAI_COMPATIBLE_MODEL", "qwen3:latest")
        .run(
            |scenario| {
                let mut scenario = scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("a")
                    .wait_for_text("Start immediately", 5000)
                    .press_key("Enter");
                for number in 1..=COMPACTION_TURNS {
                    let question = format!("Question {number}");
                    let marker = format!("Answer {number} done.");
                    if number > 1 {
                        scenario = scenario.press_key("Enter");
                    }
                    scenario = scenario
                        .step(common::wait_for_prompt_composer())
                        .write_text(question.clone())
                        .wait_for_text(question, 3000)
                        .press_key("Enter")
                        .eventually(
                            Duration::from_secs(30),
                            Duration::from_millis(100),
                            move |frame| {
                                let full = Region::full(frame.cols(), frame.rows());

                                assertion::match_text_in_region(frame, &marker, &full)
                            },
                        );
                }

                scenario
                    .wait_for_text(COMPACTION_NOTICE, 5000)
                    .capture_labeled("harness_compaction_notice", "Earlier turns compacted")
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, COMPACTION_NOTICE, &full);
                    assertion::assert_text_in_region(
                        frame,
                        "openai-compatible/qwen3:latest to fit the context window.",
                        &full,
                    );
                    assertion::assert_text_in_region(
                        frame,
                        &format!("Answer {COMPACTION_TURNS} done."),
                        &full,
                    );
                })
            },
        )
        .await?;

    let requests = server.received_requests().await.unwrap_or_default();
    let compactions = requests
        .iter()
        .filter(|request| {
            String::from_utf8_lossy(&request.body).contains("Conversation source to summarize")
        })
        .count();
    assert_eq!(compactions, 1, "the session should compact once");

    Ok(())
}

/// Answer the scripted provider returns to every sandbox scenario turn.
const SANDBOX_ANSWER: &str = "Answered without the sandbox.";

/// Journey step that removes the running `agentty` copy at `binary`, the
/// sandbox helper it registered at startup, as an upgrade that deletes the
/// old executable would.
fn remove_sandbox_helper(binary: PathBuf) -> Journey {
    Journey::new("remove_sandbox_helper")
        .with_description("Delete the running executable, which is the sandbox helper")
        .step(Step::eventually(
            Duration::from_secs(1),
            Duration::from_millis(10),
            move |frame| match std::fs::remove_file(&binary) {
                // Retries on the next poll; on timeout the failure names the
                // I/O error.
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    assertion::match_text_in_region(
                        frame,
                        &format!("E2E sandbox helper removed ({error})"),
                        &Region::full(frame.cols(), frame.rows()),
                    )
                }
                _ => Ok(()),
            },
        ))
}

/// The session shows once that commands run without the sandbox when it
/// cannot start, here because the running executable, its helper, is gone.
#[tokio::test]
async fn test_harness_session_warns_when_commands_run_without_the_sandbox() -> E2eResult {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains("List the files"))
        .respond_with(answer(SANDBOX_ANSWER))
        .mount(&server)
        .await;
    let binary_directory = tempfile::tempdir()?;
    let binary = binary_directory.path().join("agentty");
    std::fs::copy(assert_cmd::cargo::cargo_bin("agentty"), &binary)?;

    // Act, Assert
    FeatureTest::new("harness_sandbox_warning")
        .with_git()
        .binary(binary.clone())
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
                    .compose(&remove_sandbox_helper(binary))
                    .write_text("List the files")
                    .wait_for_text("List the files", 3000)
                    .press_key("Enter")
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());

                            assertion::match_text_in_region(frame, SANDBOX_ANSWER, &full)
                        },
                    )
                    .wait_for_stable_frame(500, 10000)
                    .capture_labeled(
                        "harness_sandbox_warning",
                        "The session warns that commands run without the sandbox",
                    )
                    // The follow-up turn offers commands again; the session
                    // already shows the unchanged warning.
                    .press_key("Enter")
                    .step(common::wait_for_prompt_composer())
                    .write_text("Again")
                    .wait_for_text("Again", 3000)
                    .press_key("Enter")
                    .eventually(
                        Duration::from_secs(30),
                        Duration::from_millis(100),
                        |frame| assertion::match_match_count(frame, SANDBOX_ANSWER, 2),
                    )
                    .wait_for_stable_frame(500, 10000)
                    .capture_labeled(
                        "harness_sandbox_warning_once",
                        "The follow-up turn adds no second warning",
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_match_count(frame, "[Sandbox Warning]", 1);
                    assertion::assert_text_in_region(
                        frame,
                        "[Sandbox Warning] Commands run without the sandbox.",
                        &full,
                    );
                })
            },
        )
        .await
}
