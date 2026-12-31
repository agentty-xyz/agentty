//! Session timing exported by the real TUI through a local OTLP receiver.

use std::fmt::Write as _;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::any_value;
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use opentelemetry_proto::tonic::trace::v1::Span;
use prost::Message;
use testty::assertion;
use testty::region::Region;
use testty::step::Step;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::fixture::{run_git, seed_session_title_candidate_project};
use super::harness::{answer, git_only_path};
use crate::common::{self, BuilderEnv, FeatureTest};

const TRACE_COMMAND: &str = "cargo test --filter 'quoted case'";
/// Answer of the unpriced local model in the usage scenario.
const UNPRICED_ANSWER: &str = "Usage reported on a local model.";
const TRACE_RESULT: &str = "Test compilation failed: 'quoted case'";

#[tokio::test]
async fn session_turn_exports_otlp_timing() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange / Act / Assert
    run_timing_scenario(false).await
}

#[tokio::test]
async fn session_turn_exports_opt_in_tool_content() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange / Act / Assert
    run_timing_scenario(true).await
}

#[tokio::test]
async fn project_sync_assistance_exports_opt_in_tool_content()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange / Act / Assert
    run_sync_assistance_scenario(true).await
}

#[tokio::test]
async fn project_sync_assistance_excludes_tool_content_by_default()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange / Act / Assert
    run_sync_assistance_scenario(false).await
}

/// Status-bar notice of a signal whose collector rejects every export.
const LOGS_NOT_EXPORTED: &str = "Telemetry: logs are not being exported (HTTP 404)";

#[tokio::test]
async fn rejected_log_export_shows_a_status_bar_notice() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange: the collector accepts traces and metrics and answers 404 for
    // logs, which carry the launch event exported in the first batch.
    let collector = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/logs"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&collector)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&collector)
        .await;
    let endpoint = format!("{}/v1/traces", collector.uri());

    // Act
    FeatureTest::new("telemetry_export_failure_notice")
        .with_terminal_size(120, 24)
        .args(["--otlp-endpoint".to_string(), endpoint])
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text(LOGS_NOT_EXPORTED, 15_000)
                    .compose(&common::switch_to_tab("Sessions"))
                    .wait_for_stable_frame(300, 5000)
            },
            |frame, _report| {
                Box::pin(async move {
                    // Shown once, in the status bar, without the endpoint.
                    let status_bar = Region::top_row(frame.cols());
                    assertion::assert_text_in_region(frame, LOGS_NOT_EXPORTED, &status_bar);
                    assertion::assert_match_count(frame, "Telemetry:", 1);
                    assertion::assert_not_visible(frame, "127.0.0.1");
                })
            },
        )
        .await?;

    // Assert
    let requests = collector.received_requests().await.unwrap_or_default();
    assert!(
        requests
            .iter()
            .any(|request| request.url.path() == "/v1/logs")
    );

    Ok(())
}

/// Status-bar warning of a traces URL whose path has no logs or metrics
/// siblings.
const LOGS_AND_METRICS_NOT_EXPORTED: &str =
    "Telemetry: logs and metrics are not being exported (endpoint must end in /v1/traces)";

#[tokio::test]
async fn custom_traces_path_warns_that_logs_and_metrics_are_not_exported()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange: the collector accepts everything, so the warning is the only
    // telemetry notice.
    let collector = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&collector)
        .await;
    let endpoint = format!("{}/otlp/traces?key=private-key", collector.uri());

    // Act
    FeatureTest::new("telemetry_unexported_signal_notice")
        .with_terminal_size(120, 24)
        .args(["--otlp-endpoint".to_string(), endpoint])
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text(LOGS_AND_METRICS_NOT_EXPORTED, 15_000)
                    .wait_for_stable_frame(300, 5000)
            },
            |frame, _report| {
                Box::pin(async move {
                    // Shown once, in the status bar, without the endpoint.
                    let status_bar = Region::top_row(frame.cols());
                    assertion::assert_text_in_region(
                        frame,
                        LOGS_AND_METRICS_NOT_EXPORTED,
                        &status_bar,
                    );
                    assertion::assert_match_count(frame, "Telemetry:", 1);
                    assertion::assert_not_visible(frame, "127.0.0.1");
                    assertion::assert_not_visible(frame, "private-key");
                })
            },
        )
        .await?;

    // Assert: only traces reach the collector.
    let requests = collector.received_requests().await.unwrap_or_default();
    assert!(
        requests
            .iter()
            .all(|request| request.url.path() == "/otlp/traces"),
        "{requests:?}"
    );

    Ok(())
}

async fn run_sync_assistance_scenario(capture: bool) -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let (server, exported, _events) = trace_receiver().await;
    let observed = Arc::clone(&exported);
    let mut args = vec![
        "--otlp-endpoint".to_string(),
        format!("{}/v1/traces", server.uri()),
    ];
    if capture {
        args.push("--otlp-capture-content".to_string());
    }

    // Act
    FeatureTest::new(if capture {
        "project_sync_otlp_tool_content"
    } else {
        "project_sync_otlp_metadata"
    })
    .with_git()
    .with_terminal_size(120, 24)
    .setup(|env| Box::pin(seed_sync_tool_trace_project(env)))
    .args(args)
    .run(
        |scenario| {
            scenario
                .compose(&common::wait_for_agentty_startup())
                .press_key("s")
                .wait_for_text("Synced test-project/main", 15_000)
                .wait_for_text("1 conflict resolved", 5000)
                .step(Step::eventually(
                    Duration::from_secs(15),
                    Duration::from_millis(50),
                    move |frame| {
                        if observed.lock().is_ok_and(|spans| {
                            spans.iter().any(|span| {
                                span.name == "utility.run"
                                    && string_attribute(span, "agentty.purpose")
                                        == Some("sync conflict assistance")
                            })
                        }) {
                            return Ok(());
                        }
                        assertion::match_text_in_region(
                            frame,
                            "utility.run",
                            &Region::full(frame.cols(), frame.rows()),
                        )
                        .map_err(|mut failure| {
                            failure.message = "Waiting for exported sync assistance trace".into();
                            failure
                        })
                    },
                ))
        },
        |frame, _report| {
            Box::pin(async move {
                assertion::assert_text_in_region(
                    frame,
                    "1 conflict resolved",
                    &Region::full(frame.cols(), frame.rows()),
                );
            })
        },
    )
    .await?;

    // Assert
    let spans = exported
        .lock()
        .map_err(|_| io::Error::other("trace receiver poisoned"))?;
    assert_tool_content(&spans, capture)?;
    assert_tool_identity(
        &spans,
        &[(
            "utility.run",
            &["agentty.harness", "agentty.purpose", "gen_ai.request.model"],
        )],
    )?;
    assert!(spans.iter().all(|span| span.name != "session.turn"));

    Ok(())
}

async fn seed_sync_tool_trace_project(env: &BuilderEnv) -> Result<(), Box<dyn std::error::Error>> {
    seed_tool_trace_project(env).await?;
    let claude = env.stub_bin.join("claude");
    let original = std::fs::read_to_string(&claude)?;
    let script = original.replace(
        "  *)\n",
        "  *)\n    printf 'resolved configuration\\n' > shared.txt\n",
    );
    assert_ne!(script, original, "sync conflict resolution inserted");
    std::fs::write(claude, script)?;

    std::fs::write(env.workdir.join("shared.txt"), "initial configuration\n")?;
    run_git(&env.workdir, &["add", "shared.txt"])?;
    run_git(&env.workdir, &["commit", "-m", "Add shared configuration"])?;
    let origin = env.agentty_root.join("sync-origin.git");
    let origin = origin.to_string_lossy().into_owned();
    run_git(&env.workdir, &["init", "--bare", &origin])?;
    run_git(&env.workdir, &["remote", "add", "origin", &origin])?;
    run_git(&env.workdir, &["push", "--set-upstream", "origin", "main"])?;

    let peer = env.agentty_root.join("sync-peer");
    let peer_path = peer.to_string_lossy().into_owned();
    run_git(
        &env.workdir,
        &["clone", "--branch", "main", &origin, &peer_path],
    )?;
    std::fs::write(peer.join("shared.txt"), "upstream configuration\n")?;
    run_git(
        &peer,
        &[
            "-c",
            "user.name=Agentty Test",
            "-c",
            "user.email=agentty@example.com",
            "commit",
            "-am",
            "Change upstream configuration",
        ],
    )?;
    run_git(&peer, &["push"])?;
    std::fs::write(env.workdir.join("shared.txt"), "local configuration\n")?;
    run_git(
        &env.workdir,
        &["commit", "-am", "Change local configuration"],
    )?;
    env.route_origin_to(
        &env.workdir,
        "ssh://git.invalid/sync-origin.git",
        std::path::Path::new(&origin),
    )?;
    common::seed_confirmed_project_remote(env, &env.workdir, "ssh://git.invalid/sync-origin.git")
        .await?;

    Ok(())
}

async fn run_timing_scenario(capture: bool) -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let (server, exported, events) = trace_receiver().await;
    let endpoint = format!("{}/v1/traces", server.uri());

    let observed = Arc::clone(&exported);
    let observed_events = Arc::clone(&events);
    let mut args = vec!["--otlp-endpoint".to_string(), endpoint];
    if capture {
        args.push("--otlp-capture-content".to_string());
    }

    // Act
    FeatureTest::new(if capture {
        "session_otlp_tool_content"
    } else {
        "session_otlp_timing"
    })
    .with_git()
    .setup(|env| Box::pin(seed_tool_trace_project(env)))
    .env("CI", "true")
    .args(args)
    .run(
        |scenario| {
            scenario
                .compose(&common::wait_for_agentty_startup())
                .compose(&common::switch_to_tab("Sessions"))
                .compose(&common::create_session_with_prompt_and_return_to_list(
                    "Private timing prompt",
                ))
                .press_key("Enter")
                .wait_for_text("Got it. What would you like me to do?", 10000)
                .press_key("q")
                .wait_for_text("Review", 10000)
                .step(Step::eventually(
                    Duration::from_secs(15),
                    Duration::from_millis(50),
                    move |frame| {
                        let ready = observed
                            .lock()
                            .is_ok_and(|spans| has_completed_trace(&spans))
                            && observed_events.lock().is_ok_and(|events| {
                                events
                                    .iter()
                                    .any(|event| event.event_name == "agentty_turn_finish")
                            });
                        if ready {
                            return Ok(());
                        }
                        assertion::match_text_in_region(
                            frame,
                            "session.turn",
                            &Region::full(frame.cols(), frame.rows()),
                        )
                        .map_err(|mut failure| {
                            failure.message =
                                "Waiting for a complete exported session trace".into();
                            failure
                        })
                    },
                ))
        },
        |frame, _report| {
            Box::pin(async move {
                assertion::assert_text_in_region(
                    frame,
                    "Review",
                    &Region::full(frame.cols(), frame.rows()),
                );
            })
        },
    )
    .await?;

    // Assert
    let spans = exported
        .lock()
        .map_err(|_| io::Error::other("trace receiver poisoned"))?
        .clone();
    assert_timing_spans(&spans)?;
    assert_tool_content(&spans, capture)?;
    assert_tool_identity(
        &spans,
        &[
            (
                "agent.run",
                &[
                    "agentty.harness",
                    "agentty.session.id",
                    "gen_ai.request.model",
                ],
            ),
            ("session.turn", &["agentty.purpose"]),
        ],
    )?;
    let events = events
        .lock()
        .map_err(|_| io::Error::other("event receiver poisoned"))?
        .clone();
    assert_usage_events(&events);

    Ok(())
}

/// Checks that usage events carry only allowlisted properties, without turn
/// content, and that the launch reports the PTY as interactive and the
/// scenario's `CI` variable.
fn assert_usage_events(events: &[LogRecord]) {
    for name in [
        "agentty_launch",
        "agentty_session_start",
        "agentty_turn_start",
        "agentty_turn_finish",
    ] {
        assert!(
            events.iter().any(|event| event.event_name == name),
            "missing usage event {name}"
        );
    }
    let allowed = [
        "app_source",
        "app_version",
        "install_method",
        "session_type",
        "agent",
        "model",
        "permission_mode",
        "ci",
        "interactive",
    ];
    for event in events {
        assert!(
            event
                .attributes
                .iter()
                .all(|attribute| allowed.contains(&attribute.key.as_str())),
            "unexpected usage event attribute in {event:?}"
        );
    }
    assert!(
        events
            .iter()
            .filter(|event| event.event_name == "agentty_launch")
            .all(|launch| {
                ["ci", "interactive"]
                    .iter()
                    .all(|key| log_string_attribute(launch, key) == Some("true"))
            }),
        "launch reports the `CI` variable and an interactive PTY"
    );
    assert!(
        events
            .iter()
            .filter(|event| event.event_name.starts_with("agentty_turn_"))
            .all(|event| {
                let has_agent = event
                    .attributes
                    .iter()
                    .any(|attribute| attribute.key == "agent");
                let has_permission_mode = event
                    .attributes
                    .iter()
                    .any(|attribute| attribute.key == "permission_mode");

                has_agent && !has_permission_mode
            }),
        "turn events report the agent without a permission mode"
    );
    assert!(!format!("{events:?}").contains("Private timing prompt"));
}

fn log_string_attribute<'a>(event: &'a LogRecord, key: &str) -> Option<&'a str> {
    event
        .attributes
        .iter()
        .find(|attribute| attribute.key == key)
        .and_then(|attribute| attribute.value.as_ref())
        .and_then(|value| match value.value.as_ref() {
            Some(any_value::Value::StringValue(value)) => Some(value.as_str()),
            _ => None,
        })
}

async fn seed_tool_trace_project(env: &BuilderEnv) -> Result<(), Box<dyn std::error::Error>> {
    seed_session_title_candidate_project(env).await?;
    let path = env.stub_bin.join("claude");
    let original = std::fs::read_to_string(&path)?;
    let payloads = [
        serde_json::json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "trace-tool", "name": "Bash", "input": {"command": TRACE_COMMAND}}]}}),
        serde_json::json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "trace-tool", "content": TRACE_RESULT, "is_error": true}]}}),
        serde_json::json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "trace-redacted", "name": "Bash", "input": {"command": "curl --token fixture-credential"}}]}}),
        serde_json::json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "trace-redacted", "content": "Authorization: Bearer fixture-credential", "is_error": true}]}}),
        serde_json::json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "trace-large", "name": "Read", "input": {"file_path": "example.rs"}}]}}),
        serde_json::json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "trace-large", "content": "é".repeat(3000)}]}}),
        serde_json::json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "trace-structured", "name": "Read", "input": {"file_path": "example.rs", "context": "é".repeat(3000)}}]}}),
        serde_json::json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "trace-structured", "content": [{"type": "text", "text": "é".repeat(3000)}]}]}}),
    ];
    let mut events = String::new();
    for event in payloads {
        let event = event.to_string().replace('\'', "'\\''");
        writeln!(&mut events, "    printf '%s\\n' '{event}'")?;
    }
    let script = original.replace("  *)\n    answer=", &format!("  *)\n{events}    answer="));
    assert_ne!(script, original, "tool events inserted");
    std::fs::write(&path, script)?;
    Ok(())
}

fn assert_timing_spans(spans: &[Span]) -> io::Result<()> {
    let turn = spans
        .iter()
        .find(|span| span.name == "session.turn")
        .ok_or_else(|| io::Error::other("missing turn root"))?;
    for name in EXPECTED_STEPS {
        let span = spans
            .iter()
            .find(|span| span.name == name && span.trace_id == turn.trace_id)
            .ok_or_else(|| io::Error::other(format!("missing {name}")))?;
        assert!(span.end_time_unix_nano >= span.start_time_unix_nano);
    }
    let queue = spans
        .iter()
        .find(|span| span.name == "queue.wait" && span.trace_id == turn.trace_id)
        .ok_or_else(|| io::Error::other("missing queue"))?;
    assert_eq!(queue.parent_span_id, turn.span_id);
    for key in [
        "agentty.session.id",
        "agentty.operation.id",
        "agentty.turn.id",
        "agentty.harness",
    ] {
        assert!(
            turn.attributes.iter().any(|attribute| attribute.key == key),
            "{key}"
        );
    }
    // The stub Claude Code reports 5 input and 9 output tokens on
    // `claude-haiku-5-5`, which the built-in list prices cover.
    assert_eq!(int_attribute(turn, "gen_ai.usage.input_tokens"), Some(5));
    assert_eq!(int_attribute(turn, "gen_ai.usage.output_tokens"), Some(9));
    assert_eq!(int_attribute(turn, "agentty.usage.requests"), Some(1));
    assert!(int_attribute(turn, "agentty.usage.cost.micro_usd").is_some_and(|cost| cost > 0));
    assert_eq!(
        string_attribute(turn, "agentty.usage.cost.basis"),
        Some("list")
    );
    assert!(
        turn.attributes
            .iter()
            .all(|attribute| !attribute.key.starts_with("agentty.usage.api_equivalent."))
    );

    Ok(())
}

/// Checks that a turn on an unpriced local model exports its token counts
/// on `session.turn` and its `chat` span, but no cost, since an unknown
/// charge is omitted rather than reported as zero.
#[tokio::test]
async fn unpriced_harness_turn_exports_usage_without_a_cost()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let (server, exported, _events) = trace_receiver().await;
    let endpoint = format!("{}/v1/traces", server.uri());
    let provider = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(answer(UNPRICED_ANSWER))
        .mount(&provider)
        .await;
    let git_directory = git_only_path()?;
    let observed = Arc::clone(&exported);

    // Act
    FeatureTest::new("session_otlp_unpriced_usage")
        .with_git()
        .with_stub_only_path()
        .env("PATH", git_directory.path().to_string_lossy())
        .env("DASHSCOPE_API_KEY", "")
        .env("KIMI_API_KEY", "")
        .env("MODEL_API_KEY", "")
        .env("OPENAI_API_KEY", "")
        .env("OPENAI_COMPATIBLE_BASE_URL", provider.uri())
        .env("OPENAI_COMPATIBLE_MODEL", "qwen3:latest")
        .args(["--otlp-endpoint".to_string(), endpoint])
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("a")
                    .wait_for_text("Start immediately", 5000)
                    .press_key("Enter")
                    .step(common::wait_for_prompt_composer())
                    .write_text("Report usage")
                    .wait_for_text("Report usage", 3000)
                    .press_key("Enter")
                    .wait_for_text(UNPRICED_ANSWER, 30000)
                    .step(Step::eventually(
                        Duration::from_secs(15),
                        Duration::from_millis(50),
                        move |frame| {
                            let ready = observed.lock().is_ok_and(|spans| {
                                spans.iter().any(|span| {
                                    span.name == "session.turn"
                                        && int_attribute(span, "gen_ai.usage.input_tokens")
                                            .is_some()
                                })
                            });
                            if ready {
                                return Ok(());
                            }
                            assertion::match_text_in_region(
                                frame,
                                "session.turn",
                                &Region::full(frame.cols(), frame.rows()),
                            )
                            .map_err(|mut failure| {
                                failure.message = "Waiting for an exported session turn".into();
                                failure
                            })
                        },
                    ))
            },
            |frame, _report| {
                Box::pin(async move {
                    assertion::assert_text_in_region(
                        frame,
                        UNPRICED_ANSWER,
                        &Region::full(frame.cols(), frame.rows()),
                    );
                })
            },
        )
        .await?;

    // Assert
    let spans = exported
        .lock()
        .map_err(|_| io::Error::other("trace receiver poisoned"))?
        .clone();
    assert_unpriced_usage(&spans)
}

/// Checks the token counts of the unpriced turn on `session.turn` and its
/// completed `chat` span, and that neither carries a cost.
fn assert_unpriced_usage(spans: &[Span]) -> Result<(), Box<dyn std::error::Error>> {
    let turn = spans
        .iter()
        .find(|span| span.name == "session.turn")
        .ok_or_else(|| io::Error::other("missing turn root"))?;
    let chat = spans
        .iter()
        .find(|span| {
            span.name == "chat qwen3:latest"
                && span.trace_id == turn.trace_id
                && string_attribute(span, "error.type").is_none()
        })
        .ok_or_else(|| io::Error::other("missing completed chat span"))?;
    assert_eq!(int_attribute(turn, "gen_ai.usage.input_tokens"), Some(30));
    assert_eq!(int_attribute(turn, "gen_ai.usage.output_tokens"), Some(7));
    assert_eq!(int_attribute(turn, "agentty.usage.requests"), Some(1));
    assert_eq!(
        int_attribute(turn, "agentty.usage.unreported_requests"),
        Some(0)
    );
    assert_eq!(
        int_attribute(chat, "agentty.context.input_tokens"),
        Some(30)
    );
    for span in [turn, chat] {
        for prefix in ["agentty.usage.cost.", "agentty.usage.api_equivalent."] {
            assert!(
                span.attributes
                    .iter()
                    .all(|attribute| !attribute.key.starts_with(prefix)),
                "{} should omit {prefix}*",
                span.name
            );
        }
    }

    Ok(())
}

fn assert_tool_content(spans: &[Span], capture: bool) -> io::Result<()> {
    assert!(!format!("{spans:?}").contains("Private timing prompt"));
    assert!(!format!("{spans:?}").contains("fixture-credential"));
    let tool = tool_span(spans, "trace-tool")?;
    assert_eq!(string_attribute(tool, "gen_ai.tool.name"), Some("Bash"));
    assert_eq!(
        string_attribute(tool, "process.executable.name"),
        Some("cargo")
    );
    assert_eq!(string_attribute(tool, "agentty.outcome"), Some("failed"));
    assert_eq!(
        string_attribute(tool, "agentty.tool.command"),
        capture.then_some(TRACE_COMMAND)
    );
    assert_eq!(
        string_attribute(tool, "gen_ai.tool.call.arguments"),
        capture.then_some(r#"{"command":"cargo test --filter 'quoted case'"}"#)
    );
    assert_eq!(
        string_attribute(tool, "gen_ai.tool.call.result"),
        capture.then_some(TRACE_RESULT)
    );
    let redacted = tool_span(spans, "trace-redacted")?;
    assert_eq!(
        string_attribute(redacted, "gen_ai.tool.call.arguments"),
        capture.then_some(r#""[REDACTED]""#)
    );
    assert_eq!(
        string_attribute(redacted, "gen_ai.tool.call.result"),
        capture.then_some("[REDACTED]")
    );
    let large = tool_span(spans, "trace-large")?;
    // The 6000-byte result keeps its first 1 KiB and last bytes within 4 KiB.
    let large_excerpt = format!(
        "{}\n[... 1968 bytes omitted ...]\n{}",
        "é".repeat(512),
        "é".repeat(1504)
    );
    assert_eq!(
        string_attribute(large, "gen_ai.tool.call.result"),
        capture.then_some(large_excerpt.as_str())
    );
    assert_eq!(
        large
            .attributes
            .iter()
            .find(|attribute| attribute.key == "agentty.tool.output.truncated")
            .and_then(|attribute| attribute.value.as_ref())
            .and_then(|value| value.value.as_ref()),
        capture.then_some(&any_value::Value::BoolValue(true))
    );

    assert_structured_previews(spans, capture)
}

/// Checks that a tool span repeats each listed identity of its named
/// ancestors, so it is attributable without joining them. The first owner
/// selects the tool call made by that run among same-named calls.
fn assert_tool_identity(spans: &[Span], owners: &[(&str, &[&str])]) -> io::Result<()> {
    let run = owners.first().map_or("", |(name, _)| *name);
    let tool = spans
        .iter()
        .filter(|span| string_attribute(span, "gen_ai.tool.call.id") == Some("trace-tool"))
        .find(|span| ancestor(spans, span, run).is_some())
        .ok_or_else(|| io::Error::other(format!("missing tool span beneath {run}")))?;
    assert_eq!(string_attribute(tool, "agentty.harness"), Some("claude"));
    for (name, keys) in owners {
        let owner = ancestor(spans, tool, name)
            .ok_or_else(|| io::Error::other(format!("missing {name} above tool span")))?;
        for key in *keys {
            let value = string_attribute(owner, key);
            assert!(value.is_some(), "{name} lacks {key}");
            assert_eq!(string_attribute(tool, key), value, "{key}");
        }
    }

    Ok(())
}

fn ancestor<'a>(spans: &'a [Span], span: &Span, name: &str) -> Option<&'a Span> {
    let mut parent_id = &span.parent_span_id;
    while let Some(parent) = spans
        .iter()
        .find(|candidate| candidate.trace_id == span.trace_id && &candidate.span_id == parent_id)
    {
        if parent.name == name {
            return Some(parent);
        }
        parent_id = &parent.parent_span_id;
    }

    None
}

fn assert_structured_previews(spans: &[Span], capture: bool) -> io::Result<()> {
    let structured = tool_span(spans, "trace-structured")?;
    for key in ["gen_ai.tool.call.arguments", "gen_ai.tool.call.result"] {
        assert_eq!(string_attribute(structured, key), None);
    }
    for (key, truncated) in [
        ("agentty.tool.input.preview", "agentty.tool.input.truncated"),
        (
            "agentty.tool.output.preview",
            "agentty.tool.output.truncated",
        ),
    ] {
        let preview = string_attribute(structured, key);
        assert_eq!(preview.is_some(), capture);
        if let Some(preview) = preview {
            assert!(preview.len() <= 4096);
            assert!(!preview.contains('�'));
        }
        assert_eq!(
            structured
                .attributes
                .iter()
                .find(|attribute| attribute.key == truncated)
                .and_then(|attribute| attribute.value.as_ref())
                .and_then(|value| value.value.as_ref()),
            capture.then_some(&any_value::Value::BoolValue(true))
        );
    }

    Ok(())
}

fn tool_span<'a>(spans: &'a [Span], id: &str) -> io::Result<&'a Span> {
    spans
        .iter()
        .find(|span| string_attribute(span, "gen_ai.tool.call.id") == Some(id))
        .ok_or_else(|| io::Error::other(format!("missing tool span {id}")))
}

fn int_attribute(span: &Span, key: &str) -> Option<i64> {
    span.attributes
        .iter()
        .find(|attribute| attribute.key == key)
        .and_then(|attribute| attribute.value.as_ref())
        .and_then(|value| match value.value.as_ref() {
            Some(any_value::Value::IntValue(value)) => Some(*value),
            _ => None,
        })
}

fn string_attribute<'a>(span: &'a Span, key: &str) -> Option<&'a str> {
    span.attributes
        .iter()
        .find(|attribute| attribute.key == key)
        .and_then(|attribute| attribute.value.as_ref())
        .and_then(|value| match value.value.as_ref() {
            Some(any_value::Value::StringValue(value)) => Some(value.as_str()),
            _ => None,
        })
}

#[tokio::test]
async fn quit_exports_active_and_queued_turn_outcomes() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let (server, exported, _events) = trace_receiver().await;
    let observed = Arc::clone(&exported);

    // Act
    FeatureTest::new("session_otlp_quit")
        .with_git()
        .setup(|env| {
            Box::pin(async move {
                seed_session_title_candidate_project(env).await?;
                let path = env.stub_bin.join("claude");
                let original_script = std::fs::read_to_string(&path)?;
                let script =
                    original_script.replace(
                        "  *)\n    answer='Got it.",
                        "  *\"Keep exit turn active\"*)\n    sleep 30\n    answer='Late \
                         response'\n    ;;\n  *)\n    answer='Got it.",
                    );
                assert_ne!(
                    script, original_script,
                    "Claude stub rewrite did not add the active-turn delay"
                );
                std::fs::write(&path, script)?;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o750))?;
                Ok(())
            })
        })
        .args([
            "--otlp-endpoint".to_string(),
            format!("{}/v1/traces", server.uri()),
        ])
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .compose(&common::create_session_with_prompt_and_return_to_list(
                        "Keep exit turn active",
                    ))
                    .compose(&common::open_selected_session_view())
                    .wait_for_text("Working...", 10000)
                    .press_key("Enter")
                    .step(common::wait_for_prompt_composer())
                    .write_text("Queued exit prompt")
                    .press_key("Enter")
                    .wait_for_text("≡ queued ›", 5000)
                    .press_key("q")
                    .compose(&common::open_quit_dialog())
                    .press_key("y")
                    .step(Step::eventually(
                        Duration::from_secs(15),
                        Duration::from_millis(50),
                        move |frame| {
                            if observed
                                .lock()
                                .expect("spans")
                                .iter()
                                .filter(|span| {
                                    span.name == "session.turn" && has_canceled_outcome(span)
                                })
                                .count()
                                == 2
                            {
                                return Ok(());
                            }
                            let mut failure = assertion::match_text_in_region(
                                frame,
                                "session.turn",
                                &Region::full(frame.cols(), frame.rows()),
                            )
                            .expect_err("span names are not displayed");
                            failure.message =
                                "Waiting for active and queued outcomes during quit".into();
                            Err(failure)
                        },
                    ))
            },
            |_frame, _report| Box::pin(async {}),
        )
        .await?;

    // Assert
    let spans = exported.lock().expect("spans");
    let turns: Vec<_> = spans
        .iter()
        .filter(|span| span.name == "session.turn")
        .collect();
    assert_eq!(turns.len(), 2);
    for turn in turns {
        assert!(has_canceled_outcome(turn));
        assert!(
            spans
                .iter()
                .any(|span| span.name == "queue.wait" && span.trace_id == turn.trace_id)
        );
    }
    assert!(!format!("{spans:?}").contains("Queued exit prompt"));

    Ok(())
}

fn has_canceled_outcome(span: &Span) -> bool {
    span.attributes.iter().any(|attribute| {
        attribute.key == "agentty.outcome"
            && attribute.value.as_ref().is_some_and(|value| {
                matches!(&value.value, Some(any_value::Value::StringValue(outcome)) if outcome == "canceled")
            })
    })
}

fn has_completed_trace(spans: &[Span]) -> bool {
    spans.iter().any(|turn| {
        turn.name == "session.turn"
            && EXPECTED_STEPS.iter().all(|name| {
                spans
                    .iter()
                    .any(|span| span.name == *name && span.trace_id == turn.trace_id)
            })
    })
}

const EXPECTED_STEPS: [&str; 9] = [
    "queue.wait",
    "workspace.prepare",
    "context.prepare",
    "admission.wait",
    "agent.run",
    "agent.attempt",
    "response.validate",
    "turn.persist",
    "postprocess",
];

type ExportedEvents = Arc<Mutex<Vec<LogRecord>>>;

async fn trace_receiver() -> (MockServer, Arc<Mutex<Vec<Span>>>, ExportedEvents) {
    let server = MockServer::start().await;
    let exported = Arc::new(Mutex::new(Vec::<Span>::new()));
    let received = Arc::clone(&exported);
    let events = ExportedEvents::default();
    let received_events = Arc::clone(&events);
    Mock::given(method("POST"))
        .and(path("/v1/logs"))
        .respond_with(move |request: &wiremock::Request| {
            let Ok(payload) = ExportLogsServiceRequest::decode(request.body.as_slice()) else {
                return ResponseTemplate::new(400);
            };
            let Ok(mut events) = received_events.lock() else {
                return ResponseTemplate::new(500);
            };
            events.extend(
                payload
                    .resource_logs
                    .into_iter()
                    .flat_map(|resource| resource.scope_logs)
                    .flat_map(|scope| scope.log_records),
            );
            ResponseTemplate::new(200)
        })
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/traces"))
        .respond_with(move |request: &wiremock::Request| {
            let Ok(payload) = ExportTraceServiceRequest::decode(request.body.as_slice()) else {
                return ResponseTemplate::new(400);
            };
            let Ok(mut spans) = received.lock() else {
                return ResponseTemplate::new(500);
            };
            spans.extend(
                payload
                    .resource_spans
                    .into_iter()
                    .flat_map(|resource| resource.scope_spans)
                    .flat_map(|scope| scope.spans),
            );
            ResponseTemplate::new(200)
        })
        .mount(&server)
        .await;

    (server, exported, events)
}
