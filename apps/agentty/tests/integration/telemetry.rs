//! Usage event contract and captured OTLP payloads.

use std::collections::BTreeMap;
use std::io;

use ag_telemetry::otlp::{OtlpExport, Service};
use agentty::analytics::{Analytics, SessionType, TurnOutcome, TurnSelection};
use agentty::app::AppError;
use agentty::domain::agent::{AgentKind, AgentSelection, AgentSelectionMetadata};
use agentty::infra::db::{DbError, acquire_instance_lock};
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::common::v1::any_value;
use prost::Message as _;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Launch-environment properties sent with launch and failure events.
const ENVIRONMENT_FLAGS: [&str; 2] = ["ci", "interactive"];

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// One exported event name with its string attributes.
type ExportedEvent = (String, BTreeMap<String, String>);

#[tokio::test]
async fn exported_events_contain_only_allowlisted_properties() -> TestResult {
    // Arrange
    let error = AppError::Workflow("private path /users/secret and prompt text".to_string());

    // Act
    let events = exported_events(|analytics| {
        analytics.record_launch();
        analytics.record_failure(&error);
    })
    .await?;

    // Assert
    let [launch, failure] = events.as_slice() else {
        unreachable!("expected a launch and a failure: {events:?}");
    };
    assert_event(launch, "agentty_launch", &[], &ENVIRONMENT_FLAGS);
    assert_event(
        failure,
        "agentty_failure",
        &[("failure_category", "workflow"), ("stage", "startup")],
        &ENVIRONMENT_FLAGS,
    );

    Ok(())
}

#[tokio::test]
async fn failures_report_fixed_categories_and_stages_without_messages() -> TestResult {
    // Arrange
    let failures = [
        (
            AppError::Db(DbError::Io(io::Error::other("secret database path"))),
            "database",
            "startup",
        ),
        (AppError::NoAgentAvailable, "no_agent", "startup"),
        (
            AppError::TerminalSetup(io::Error::other("secret terminal device")),
            "terminal",
            "startup",
        ),
        (
            AppError::Terminal(io::Error::other("secret terminal device")),
            "terminal",
            "runtime",
        ),
    ];

    // Act
    let events = exported_events(|analytics| {
        for (error, _, _) in &failures {
            analytics.record_failure(error);
        }
    })
    .await?;

    // Assert
    assert_eq!(events.len(), failures.len());
    for (event, (_, category, stage)) in events.iter().zip(failures) {
        assert_event(
            event,
            "agentty_failure",
            &[("failure_category", category), ("stage", stage)],
            &ENVIRONMENT_FLAGS,
        );
    }

    Ok(())
}

#[tokio::test]
async fn session_and_turn_lifecycle_events_report_only_bounded_metadata() -> TestResult {
    // Arrange
    let session_types = [
        (SessionType::Regular, "regular"),
        (SessionType::Draft, "draft"),
        (SessionType::Fork, "fork"),
    ];
    let agents = [AgentKind::Codex, AgentKind::Claude, AgentKind::Antigravity]
        .map(|kind| AgentSelection::new(kind, kind.default_model()));

    // Act
    let events = exported_events(|analytics| {
        for (session_type, _) in session_types {
            analytics.record_session_start(session_type, agents[0]);
        }
        for turn in agents.map(|agent| TurnSelection { agent }) {
            analytics.record_turn_start(turn);
            analytics.record_turn_end(turn, TurnOutcome::Finished);
            analytics.record_turn_end(turn, TurnOutcome::Interrupted);
        }
    })
    .await?;

    // Assert
    assert_eq!(events.len(), session_types.len() + agents.len() * 3);
    let (session_events, turn_events) = events.split_at(session_types.len());
    for (event, (_, expected_type)) in session_events.iter().zip(session_types) {
        assert_event(
            event,
            "agentty_session_start",
            &[
                ("session_type", expected_type),
                ("agent", agents[0].kind().name()),
                ("model", agents[0].model().as_str()),
            ],
            &[],
        );
    }
    for (turn_events, agent) in turn_events.as_chunks::<3>().0.iter().zip(agents) {
        for (event, name) in turn_events.iter().zip([
            "agentty_turn_start",
            "agentty_turn_finish",
            "agentty_turn_interrupt",
        ]) {
            assert_event(
                event,
                name,
                &[
                    ("agent", agent.kind().name()),
                    ("model", agent.model().as_str()),
                ],
                &[],
            );
        }
    }

    Ok(())
}

/// Returns what a local collector receives from the events `record` records.
async fn exported_events(record: impl FnOnce(&Analytics)) -> TestResult<Vec<ExportedEvent>> {
    let collector = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&collector)
        .await;
    let export = OtlpExport::start_with_events(
        Some(&format!("{}/v1/traces", collector.uri())),
        Service {
            name: "agentty-test",
            user_id: None,
            version: "0.0.0",
        },
    )
    .await?
    .ok_or("export should start")?;
    record(&Analytics::new(
        export.event_log().ok_or("events should be exported")?,
    ));
    export.shutdown().await;

    let mut events = Vec::new();
    for request in collector.received_requests().await.unwrap_or_default() {
        assert_eq!(request.url.path(), "/v1/logs");
        let records = ExportLogsServiceRequest::decode(request.body.as_slice())?
            .resource_logs
            .into_iter()
            .flat_map(|resource| resource.scope_logs)
            .flat_map(|scope| scope.log_records);
        for record in records {
            let mut properties = BTreeMap::new();
            for attribute in record.attributes {
                let Some(any_value::Value::StringValue(value)) =
                    attribute.value.and_then(|value| value.value)
                else {
                    return Err(format!("`{}` is not a string", attribute.key).into());
                };
                properties.insert(attribute.key, value);
            }
            events.push((record.event_name, properties));
        }
    }

    Ok(events)
}

/// Checks that an event's properties are exactly the common properties,
/// `event_properties`, and the boolean-like `flags`, whose values depend on
/// the test process environment.
fn assert_event(
    (event_name, properties): &ExportedEvent,
    name: &str,
    event_properties: &[(&str, &str)],
    flags: &[&str],
) {
    assert_eq!(event_name, name);
    let common = [
        ("app_source", "cli"),
        ("app_version", env!("CARGO_PKG_VERSION")),
        ("install_method", "unknown"),
    ];
    for &(key, value) in common.iter().chain(event_properties) {
        assert_eq!(properties[key], value, "{key}");
    }
    for &key in flags {
        assert!(
            ["true", "false"].contains(&properties[key].as_str()),
            "{key} is boolean-like"
        );
    }
    assert_eq!(
        properties.len(),
        common.len() + event_properties.len() + flags.len()
    );
}

#[tokio::test]
async fn environment_configuration_does_not_enable_otlp_without_the_argument() {
    // Arrange
    let root = tempfile::tempdir().expect("root");
    let _owner = acquire_instance_lock(root.path()).await.expect("lock");
    let receiver = MockServer::start().await;

    // Act
    let output = tokio::process::Command::new(assert_cmd::cargo::cargo_bin!("agentty"))
        .arg("--no-update")
        .env("AGENTTY_ROOT", root.path())
        .env("OTEL_EXPORTER_OTLP_ENDPOINT", receiver.uri())
        .env("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", "invalid endpoint")
        .env("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc")
        .output()
        .await
        .expect("application output");

    // Assert
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Another Agentty instance"));
    assert!(
        receiver
            .received_requests()
            .await
            .expect("requests")
            .is_empty()
    );
}

#[tokio::test]
async fn invalid_cli_endpoint_fails_before_application_startup() {
    // Arrange
    let root = tempfile::tempdir().expect("root");

    // Act
    let output = tokio::process::Command::new(assert_cmd::cargo::cargo_bin!("agentty"))
        .args(["--otlp-endpoint", "http://user:private@host/traces"])
        .env("AGENTTY_ROOT", root.path())
        .output()
        .await
        .expect("application output");

    // Assert
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("--otlp-endpoint"));
    assert!(!stderr.contains("private"));
    assert_eq!(
        std::fs::read_dir(root.path())
            .expect("root entries")
            .count(),
        0
    );
}
