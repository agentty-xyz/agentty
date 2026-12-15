//! CLI argument parsing, telemetry setup, and startup failure tests for the
//! entry point.

use std::collections::BTreeSet;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;
use std::{env, fs};

use ag_contracts::{Delegation, ReasoningLevel};
use ag_telemetry::otlp::{OtlpExport, Service};
use agentty::analytics::Analytics;
use agentty::app::{App, AppError, Tab};
use agentty::domain::agent::AgentKind;
use agentty::infra::db::{DB_DIR, DB_FILE, acquire_instance_lock};
use agentty::infra::platform::DEFAULT_PLATFORM_URL;
use agentty::runtime::headless::QuestionPolicy;
use clap::Parser;
use clap::error::ErrorKind;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::any_value;
use prost::Message as _;
use uuid::Uuid;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::{
    AuthCommand, Cli, Command, ItselfCommand, RunArgs, host_name, interactive_export_routes,
    report_export_failures, run, run_with_analytics,
};

const LOCK_FAILURE_CHILD_ENV: &str = "AGENTTY_LOCK_FAILURE_CHILD";
const TRACED_STARTUP_CHILD_ENV: &str = "AGENTTY_TRACED_STARTUP_CHILD";
const OWNED_ROOT_CHILD_ENV: &str = "AGENTTY_OWNED_ROOT_CHILD";
const DATABASE_FAILURE_CHILD_ENV: &str = "AGENTTY_DATABASE_FAILURE_CHILD";
const TELEMETRY_STARTUP_CHILD_ENV: &str = "AGENTTY_TELEMETRY_STARTUP_CHILD";
const DELETED_CWD_CHILD_ENV: &str = "AGENTTY_DELETED_CWD_CHILD";

async fn closed_runtime(_app: &mut App) -> Result<(), AppError> {
    Err(AppError::Terminal(std::io::Error::other("terminal closed")))
}

async fn root_working_dir_runtime(app: &mut App) -> Result<(), AppError> {
    if app.working_dir() == std::path::Path::new("/") {
        return Ok(());
    }

    Err(AppError::Workflow(format!(
        "unexpected working directory: {}",
        app.working_dir().display()
    )))
}

async fn traced_closed_runtime(app: &mut App) -> Result<(), AppError> {
    let available_tabs = app.tabs.available_tabs();
    assert!(
        available_tabs.contains(&Tab::Platform),
        "{available_tabs:?}"
    );
    assert_eq!(
        ag_telemetry::Context::current()
            .get::<ag_telemetry::CaptureToolContent>()
            .expect("startup capture policy")
            .0,
        env::var_os("AGENTTY_TEST_CAPTURE_CONTENT").is_some()
    );
    ag_telemetry::Span::root("startup-test", Vec::new())
        .scope(async {})
        .await;

    closed_runtime(app).await
}

/// Returns the options of the headless run `cli` parsed, if it is one.
fn run_args(cli: &Cli) -> Option<&RunArgs> {
    match &cli.command {
        Some(Command::Run(args)) => Some(args),
        Some(Command::Auth(_) | Command::Itself(_)) | None => None,
    }
}

#[test]
fn cli_parses_self_update_without_a_headless_project() {
    // Arrange / Act
    let update = Cli::try_parse_from(["agentty", "self", "update"]).expect("self update");
    let with_flag = Cli::try_parse_from(["agentty", "self", "update", "--disable-telemetry"])
        .expect("a global flag after the command");
    let unknown = Cli::try_parse_from(["agentty", "self", "update", "--force"])
        .expect_err("an update takes no options");
    let missing = Cli::try_parse_from(["agentty", "self"]).expect_err("a self action is required");
    let help = Cli::try_parse_from(["agentty", "self", "update", "--help"])
        .expect_err("help is shown as an error");

    // Assert
    assert!(matches!(
        &update.command,
        Some(Command::Itself(args)) if matches!(args.command, ItselfCommand::Update)
    ));
    assert!(with_flag.disable_telemetry);
    assert!(update.headless_project().is_none());
    assert_eq!(unknown.kind(), ErrorKind::UnknownArgument);
    assert_eq!(
        missing.kind(),
        ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
    );
    let help = help.to_string();
    for exit_code in [
        "Exits 0 when Agentty was updated",
        "3 when this installation cannot be updated in place",
        "4 when its installer failed",
    ] {
        assert!(help.contains(exit_code), "{help}");
    }
}

#[test]
fn cli_defaults_to_automatic_updates() {
    // Arrange / Act
    let cli = Cli::try_parse_from(["agentty"]).expect("default arguments should parse");

    // Assert
    assert!(!cli.no_update);
    assert!(!cli.otlp_capture_content);
}

#[test]
fn cli_parses_auth_login_with_its_options_and_a_platform_after_it() {
    // Arrange / Act
    let plain = Cli::try_parse_from(["agentty", "auth", "login"]).expect("a plain login");
    let full = Cli::try_parse_from([
        "agentty",
        "auth",
        "login",
        "--force",
        "--open",
        "--platform-url",
        "http://127.0.0.1:8080",
    ])
    .expect("a login with every option");
    let unknown = Cli::try_parse_from(["agentty", "auth", "login", "--token", "x"])
        .expect_err("a login takes no token");
    let missing = Cli::try_parse_from(["agentty", "auth"]).expect_err("an auth action is required");

    // Assert
    let login_of = |cli: &Cli| match &cli.command {
        Some(Command::Auth(auth)) => match &auth.command {
            AuthCommand::Login(args) => Some((args.force, args.open)),
            AuthCommand::Logout => None,
        },
        Some(Command::Run(_) | Command::Itself(_)) | None => None,
    };
    assert_eq!(login_of(&plain), Some((false, false)));
    assert_eq!(login_of(&full), Some((true, true)));
    assert_eq!(full.platform_url, "http://127.0.0.1:8080");
    assert_eq!(plain.platform_url, DEFAULT_PLATFORM_URL);
    assert!(plain.headless_project().is_none());
    assert_eq!(unknown.kind(), ErrorKind::UnknownArgument);
    assert_eq!(
        missing.kind(),
        ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
    );
}

#[test]
fn cli_parses_auth_logout_with_a_platform_after_it_and_no_other_option() {
    // Arrange / Act
    let plain = Cli::try_parse_from(["agentty", "auth", "logout"]).expect("a plain logout");
    let platform = Cli::try_parse_from([
        "agentty",
        "auth",
        "logout",
        "--platform-url",
        "http://127.0.0.1:8080",
    ])
    .expect("a logout of another platform");
    let unknown = Cli::try_parse_from(["agentty", "auth", "logout", "--force"])
        .expect_err("a logout takes no options of its own");

    // Assert
    let is_logout = |cli: &Cli| {
        matches!(
            &cli.command,
            Some(Command::Auth(auth)) if matches!(auth.command, AuthCommand::Logout)
        )
    };
    assert!(is_logout(&plain));
    assert!(is_logout(&platform));
    assert_eq!(platform.platform_url, "http://127.0.0.1:8080");
    assert!(plain.headless_project().is_none());
    assert_eq!(unknown.kind(), ErrorKind::UnknownArgument);
}

#[test]
fn cli_parses_the_platform_url_with_a_default() {
    // Arrange / Act
    let default = Cli::try_parse_from(["agentty"]).expect("default arguments");
    let custom = Cli::try_parse_from(["agentty", "--platform-url", "https://platform.example"])
        .expect("a platform URL should parse");
    let local = Cli::try_parse_from(["agentty", "--platform-url", "http://127.0.0.1:8080/"])
        .expect("a loopback platform should parse");
    let plain_remote =
        Cli::try_parse_from(["agentty", "--platform-url", "http://platform.example"])
            .expect_err("plain http needs a loopback host");

    // Assert
    assert_eq!(default.platform_url, "https://platform.agentty.xyz");
    assert_eq!(custom.platform_url, "https://platform.example");
    assert_eq!(local.platform_url, "http://127.0.0.1:8080");
    assert_eq!(plain_remote.kind(), ErrorKind::ValueValidation);
}

#[test]
fn host_name_reads_this_computer_name_as_text() {
    // Arrange / Act
    let name = host_name();

    // Assert
    assert!(!name.contains('\0'));
}

#[test]
fn cli_rejects_the_standalone_remote_control_flags() {
    // Arrange: remote control runs only through a platform.
    let removed: [&[&str]; 4] = [
        &["--experimental-remote"],
        &["--remote-relay", "wss://relay.example"],
        &["--remote-control-port", "0"],
        &["--remote-control-host", "box.tailnet.ts.net"],
    ];

    for args in removed {
        // Act
        let result = Cli::try_parse_from(std::iter::once("agentty").chain(args.iter().copied()));

        // Assert
        assert_eq!(
            result.expect_err("the flag should be rejected").kind(),
            ErrorKind::UnknownArgument,
            "{args:?}"
        );
    }
}

#[test]
fn cli_parses_a_cost_cap_only_for_a_harness_run() {
    // Arrange
    let run = [
        "agentty",
        "run",
        "--project",
        "/tmp/project",
        "--model",
        "muse-spark-1.3",
        "--prompt",
        "Hello",
    ];

    // Act
    let capped = Cli::try_parse_from(run.into_iter().chain(["--max-cost-usd", "0.25"]))
        .expect("a capped run should parse");
    let uncapped = Cli::try_parse_from(run).expect("an uncapped run should parse");
    let on_claude =
        Cli::try_parse_from(
            run.into_iter()
                .chain(["--agent", "claude", "--max-cost-usd", "1"]),
        )
        .expect("a capped agent CLI run parses before it is validated");
    let invalid = Cli::try_parse_from(run.into_iter().chain(["--max-cost-usd", "0"]))
        .expect_err("a zero cap is invalid");

    // Assert
    let capped_args = run_args(&capped).expect("a run command");
    assert!(capped_args.validate().is_ok());
    let request = capped_args.request().expect("request");
    let cap = request.cost_cap.expect("a cost cap");
    assert_eq!(cap.max_micro_usd(), 250_000);
    assert_eq!(capped.harness_cost_cap(), Some(cap));
    assert_eq!(uncapped.harness_cost_cap(), None);
    assert_eq!(
        Cli::try_parse_from(["agentty"])
            .expect("TUI")
            .harness_cost_cap(),
        None
    );
    let rejected = run_args(&on_claude)
        .expect("a run command")
        .validate()
        .expect_err("a cap on an agent CLI is rejected");
    assert_eq!(rejected.kind(), ErrorKind::ArgumentConflict);
    assert_eq!(rejected.exit_code(), 2);
    let message = rejected.to_string();
    assert!(
        message.contains("`--max-cost-usd` needs `--agent harness`: `claude` reports"),
        "{message}"
    );
    assert!(message.contains("agentty run"), "{message}");
    assert_eq!(invalid.kind(), ErrorKind::ValueValidation);
    assert!(invalid.to_string().contains("got `0`"), "{invalid}");
}

#[test]
fn cli_parses_a_headless_run_with_the_trace_flags_after_it() {
    // Arrange
    let run = [
        "agentty",
        "run",
        "--project",
        "/tmp/project",
        "--model",
        "muse-spark-1.3",
        "--prompt",
        "Hello",
    ];

    // Act
    let cli = Cli::try_parse_from(run.into_iter().chain([
        "--effort",
        "low",
        "--follow-up",
        "Next",
        "--follow-up",
        "Last",
        "--otlp-endpoint",
        "http://127.0.0.1:4318/v1/traces",
        "--otlp-capture-content",
    ]))
    .expect("a headless run should parse");
    let both_prompts = Cli::try_parse_from(run.into_iter().chain(["--prompt-file", "prompt.md"]))
        .expect_err("one prompt source only");
    let no_prompt = Cli::try_parse_from(&run[..6]).expect_err("a prompt is required");
    let bad_effort = Cli::try_parse_from(run.into_iter().chain(["--effort", "extreme"]))
        .expect_err("unknown effort");
    let on_claude = Cli::try_parse_from(run.into_iter().chain(["--agent", "claude"]))
        .expect("an agent CLI run should parse");
    let bad_agent = Cli::try_parse_from(run.into_iter().chain(["--agent", "cursor"]))
        .expect_err("unknown agent");

    // Assert
    assert_eq!(cli.headless_project(), Some(Path::new("/tmp/project")));
    assert!(cli.otlp_capture_content);
    let request = run_args(&cli)
        .expect("a run command")
        .request()
        .expect("request");
    assert_eq!(request.prompt, "Hello");
    assert_eq!(request.follow_ups, ["Next", "Last"]);
    assert_eq!(request.effort, Some(ReasoningLevel::Low));
    assert_eq!(request.answer_questions, QuestionPolicy::Fail);
    assert_eq!(request.agent, AgentKind::Harness);
    assert_eq!(request.delegation, Delegation::Off);
    assert_eq!(
        run_args(&on_claude).map(|args| args.agent),
        Some(AgentKind::Claude)
    );
    assert_eq!(bad_agent.kind(), ErrorKind::InvalidValue);
    assert!(
        bad_agent
            .to_string()
            .contains("[possible values: harness, claude, codex, antigravity]"),
        "{bad_agent}"
    );
    assert_eq!(both_prompts.kind(), ErrorKind::ArgumentConflict);
    assert_eq!(no_prompt.kind(), ErrorKind::MissingRequiredArgument);
    assert_eq!(bad_effort.kind(), ErrorKind::ValueValidation);
    assert_eq!(
        Cli::try_parse_from(["agentty"])
            .expect("TUI")
            .headless_project(),
        None
    );
}

#[test]
fn a_headless_run_delegates_only_on_the_harness_and_names_a_model_only_with_the_flag() {
    // Arrange
    let run = [
        "agentty",
        "run",
        "--project",
        "/tmp/project",
        "--model",
        "claude-sonnet-5-5",
        "--prompt",
        "Hello",
    ];
    let delegation = |arguments: &[&'static str]| {
        Cli::try_parse_from(run.into_iter().chain(arguments.iter().copied())).map(|cli| {
            run_args(&cli).map(|args| {
                args.request()
                    .map(|request| request.delegation)
                    .map_err(|error| error.to_string())
            })
        })
    };

    // Act
    let same_model = delegation(&["--delegate"]);
    let named = delegation(&["--delegate", "--delegate-model", "claude-haiku-5-5"]);
    let on_claude = delegation(&["--delegate", "--agent", "claude"]);
    let model_alone = delegation(&["--delegate-model", "claude-haiku-5-5"]);

    // Assert
    assert_eq!(
        same_model.expect("the flag should parse"),
        Some(Ok(Delegation::On { model: None }))
    );
    assert_eq!(
        named.expect("the model should parse"),
        Some(Ok(Delegation::On {
            model: Some("claude-haiku-5-5".to_string())
        }))
    );
    assert_eq!(
        on_claude.expect("the flag should parse on an agent CLI"),
        Some(Err("`--delegate` needs the native harness: the `claude` \
                  agent CLI cannot delegate. Drop the flag or use \
                  `--agent harness`."
            .to_string()))
    );
    assert_eq!(
        model_alone.expect_err("the model needs the flag").kind(),
        ErrorKind::MissingRequiredArgument
    );
}

#[test]
fn cli_parses_no_update_flag() {
    // Arrange / Act
    let cli = Cli::try_parse_from(["agentty", "--no-update"]).expect("--no-update should parse");

    // Assert
    assert!(cli.no_update);
}

#[test]
fn cli_rejects_retired_experimental_flags() {
    // Arrange
    let retired_flags = [
        "--experimental-graph",
        "--experimental-harness",
        "--experimental-multi-agent",
        "--experimental-platform",
    ];

    for flag in retired_flags {
        // Act
        let result = Cli::try_parse_from(["agentty", flag]);

        // Assert
        assert!(result.is_err(), "{flag} should be rejected");
    }
}

#[test]
fn cli_requires_an_explicit_otlp_endpoint() {
    // Arrange / Act
    let disabled = Cli::try_parse_from(["agentty"]).expect("default arguments");
    let enabled = Cli::try_parse_from([
        "agentty",
        "--otlp-endpoint",
        "http://localhost:4318/v1/traces",
    ])
    .expect("OTLP arguments");
    let missing = Cli::try_parse_from(["agentty", "--otlp-endpoint"]);

    // Assert
    assert!(disabled.otlp_endpoint.is_none());
    assert_eq!(
        enabled.otlp_endpoint.as_deref(),
        Some("http://localhost:4318/v1/traces")
    );
    assert!(missing.is_err());
}

#[test]
fn cli_enables_posthog_telemetry_unless_disabled() {
    // Arrange / Act
    let default = Cli::try_parse_from(["agentty"]).expect("default arguments");
    let disabled =
        Cli::try_parse_from(["agentty", "--disable-telemetry"]).expect("telemetry opt-out");

    // Assert
    assert!(!default.disable_telemetry);
    assert!(disabled.disable_telemetry);
}

#[test]
fn cli_rejects_unknown_arguments() {
    // Arrange / Act
    let error =
        Cli::try_parse_from(["agentty", "--no-updte"]).expect_err("unknown arguments should fail");

    // Assert
    assert_eq!(error.kind(), ErrorKind::UnknownArgument);
}

#[test]
fn content_capture_requires_an_explicit_export_destination() {
    // Arrange / Act
    let missing = Cli::try_parse_from(["agentty", "--otlp-capture-content"])
        .expect_err("capture requires an endpoint");
    let enabled = Cli::try_parse_from([
        "agentty",
        "--otlp-endpoint",
        "http://localhost:4318/v1/traces",
        "--otlp-capture-content",
    ])
    .expect("explicit content capture");

    // Assert
    assert_eq!(missing.kind(), ErrorKind::MissingRequiredArgument);
    assert!(enabled.otlp_capture_content);
}

#[tokio::test]
async fn telemetry_wrapper_preserves_application_results() {
    // Arrange
    let analytics =
        Analytics::new("token", "http://127.0.0.1:0", "installation").expect("enabled telemetry");

    // Act
    let success = run_with_analytics(async { Ok(()) }, Some(&analytics)).await;
    let disabled = run_with_analytics(async { Ok(()) }, None).await;
    let failure = run_with_analytics(
        async { Err::<(), _>(AppError::Workflow("private error".to_string())) },
        Some(&analytics),
    )
    .await;

    // Assert
    assert!(success.is_ok());
    assert!(disabled.is_ok());
    assert!(matches!(failure, Err(AppError::Workflow(_))));
}

#[tokio::test]
async fn export_failures_are_reported_one_line_each_until_the_export_shuts_down() {
    // Arrange
    let collector = MockServer::start().await;
    Mock::given(wiremock::matchers::method("POST"))
        .respond_with(ResponseTemplate::new(404))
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
    .await
    .expect("export starts")
    .expect("endpoint given");
    let failures = export.failures();
    let event_log = export.event_log().expect("event log");
    event_log.emit("agentty_launch", &[]);
    let mut output = Vec::new();

    // Act
    tokio::join!(
        report_export_failures(failures.subscribe(), &mut output),
        export.shutdown()
    );

    // Assert
    let output = String::from_utf8(output).expect("UTF-8 report");
    let lines = output.lines().collect::<Vec<_>>();
    assert!(
        lines.contains(&"Telemetry: logs are not being exported (HTTP 404)"),
        "{output}"
    );
    assert_eq!(
        lines.len(),
        failures.snapshot().len(),
        "one line per signal and reason: {output}"
    );
    assert!(!output.contains(&collector.uri()));
}

#[tokio::test]
async fn only_the_terminal_ui_receives_the_export_routes() {
    // Arrange
    let export = OtlpExport::start_with_events(
        Some("http://127.0.0.1:9/traces"),
        Service {
            name: "agentty-test",
            user_id: None,
            version: "0.0.0",
        },
    )
    .await
    .expect("export starts")
    .expect("endpoint given");

    // Act
    let interactive = interactive_export_routes(Some(&export), false);
    let headless = interactive_export_routes(Some(&export), true);
    let disabled = interactive_export_routes(None, false);

    // Assert
    assert_eq!(interactive.as_ref(), Some(export.routes()));
    assert_eq!(headless, None);
    assert_eq!(disabled, None);
    export.shutdown().await;
}

#[tokio::test]
async fn startup_failure_does_not_wait_for_unresponsive_telemetry_host() {
    // Arrange
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
    let host = format!(
        "http://{}",
        listener.local_addr().expect("listener address")
    );
    let analytics = Analytics::new("token", &host, "installation").expect("configured destination");

    // Act
    let outcome = tokio::time::timeout(
        Duration::from_secs(1),
        run_with_analytics(
            async { Err::<(), _>(AppError::Workflow("startup failure".to_string())) },
            Some(&analytics),
        ),
    )
    .await;

    // Assert
    assert!(matches!(outcome, Ok(Err(AppError::Workflow(_)))));
}

#[tokio::test]
async fn run_reports_instance_lock_parent_creation_failure() {
    if env::var_os(LOCK_FAILURE_CHILD_ENV).is_some() {
        // Arrange
        let cli = Cli {
            command: None,
            disable_telemetry: false,
            no_update: false,
            otlp_capture_content: false,
            otlp_endpoint: None,
            platform_url: DEFAULT_PLATFORM_URL.to_string(),
        };

        // Act
        let error = run(cli, closed_runtime)
            .await
            .expect_err("startup should reject a file-backed root");

        // Assert
        assert!(matches!(error, AppError::Workflow(_)));
        assert!(
            error
                .to_string()
                .contains("Failed to acquire the Agentty instance lock")
        );

        return;
    }

    // Arrange
    let temp_dir = tempfile::tempdir().expect("temp dir should be created");
    let blocking_root = temp_dir.path().join("agentty-root");
    tokio::fs::write(&blocking_root, b"")
        .await
        .expect("blocking root file should be created");
    let test_binary = env::current_exe().expect("test binary path should resolve");

    // Act
    let status = tokio::process::Command::new(test_binary)
        .arg("--exact")
        .arg("tests::run_reports_instance_lock_parent_creation_failure")
        .env(LOCK_FAILURE_CHILD_ENV, "1")
        .env("AGENTTY_ROOT", blocking_root)
        .status()
        .await
        .expect("isolated startup test should run");

    // Assert
    assert!(status.success());
}

#[tokio::test]
async fn run_rejects_an_incomplete_otlp_endpoint_before_startup() {
    // Arrange
    let cli = Cli {
        command: None,
        disable_telemetry: false,
        no_update: false,
        otlp_capture_content: false,
        otlp_endpoint: Some("http://localhost:4318".to_string()),
        platform_url: DEFAULT_PLATFORM_URL.to_string(),
    };

    // Act
    let error = run(cli, closed_runtime)
        .await
        .expect_err("an endpoint without a traces path should be rejected");

    // Assert
    assert!(matches!(error, AppError::Workflow(_)));
    assert!(error.to_string().contains("--otlp-endpoint"));
}

#[tokio::test]
async fn run_exports_nothing_when_startup_fails_before_the_database_opens() {
    if env::var_os(TRACED_STARTUP_CHILD_ENV).is_some() {
        // Arrange
        let cli = Cli {
            command: None,
            disable_telemetry: false,
            no_update: false,
            otlp_capture_content: false,
            otlp_endpoint: env::var("AGENTTY_TEST_OTLP_ENDPOINT").ok(),
            platform_url: DEFAULT_PLATFORM_URL.to_string(),
        };

        // Act
        let error = run(cli, closed_runtime)
            .await
            .expect_err("startup should reject a file-backed root");

        // Assert
        assert!(
            error
                .to_string()
                .contains("Failed to acquire the Agentty instance lock")
        );

        return;
    }

    // Arrange
    let temp_dir = tempfile::tempdir().expect("temp dir should be created");
    let blocking_root = temp_dir.path().join("agentty-root");
    tokio::fs::write(&blocking_root, b"")
        .await
        .expect("blocking root file should be created");
    let test_binary = env::current_exe().expect("test binary path should resolve");
    let server = MockServer::start().await;

    // Act
    let status = tokio::process::Command::new(test_binary)
        .arg("--exact")
        .arg("tests::run_exports_nothing_when_startup_fails_before_the_database_opens")
        .env(TRACED_STARTUP_CHILD_ENV, "1")
        .env("AGENTTY_ROOT", blocking_root)
        .env(
            "AGENTTY_TEST_OTLP_ENDPOINT",
            format!("{}/v1/traces", server.uri()),
        )
        .status()
        .await
        .expect("isolated traced startup test should run");

    // Assert
    assert!(status.success());
    assert!(
        server
            .received_requests()
            .await
            .expect("requests")
            .is_empty()
    );
}

#[tokio::test]
async fn run_rejects_an_owned_root_before_opening_the_database() {
    if env::var_os(OWNED_ROOT_CHILD_ENV).is_some() {
        // Arrange / Act
        let error = run(
            Cli {
                command: None,
                disable_telemetry: false,
                no_update: true,
                otlp_capture_content: false,
                otlp_endpoint: None,
                platform_url: DEFAULT_PLATFORM_URL.to_string(),
            },
            closed_runtime,
        )
        .await
        .expect_err("root is owned");

        // Assert
        assert!(
            error
                .to_string()
                .contains("Another Agentty instance is already using")
        );

        return;
    }

    // Arrange
    let root = tempfile::tempdir().expect("root");
    let owner = acquire_instance_lock(root.path())
        .await
        .expect("owner lock");
    let database_path = root.path().join(DB_DIR).join(DB_FILE);

    // Act
    let status = tokio::process::Command::new(env::current_exe().expect("test binary"))
        .arg("--exact")
        .arg("tests::run_rejects_an_owned_root_before_opening_the_database")
        .env(OWNED_ROOT_CHILD_ENV, "1")
        .env("AGENTTY_ROOT", root.path())
        .status()
        .await
        .expect("contending process");

    // Assert
    assert!(status.success());
    assert!(
        !database_path.exists(),
        "contention must precede database creation"
    );
    drop(owner);
}

#[tokio::test]
async fn run_releases_instance_lock_after_database_open_failure() {
    if env::var_os(DATABASE_FAILURE_CHILD_ENV).is_some() {
        // Arrange / Act
        let error = run(
            Cli {
                command: None,
                disable_telemetry: false,
                no_update: true,
                otlp_capture_content: false,
                otlp_endpoint: None,
                platform_url: DEFAULT_PLATFORM_URL.to_string(),
            },
            closed_runtime,
        )
        .await
        .expect_err("database path is a directory");

        // Assert
        assert!(matches!(error, AppError::Db(_)));
        let root = env::var_os("AGENTTY_ROOT").expect("the parent names the Agentty root");
        let _owner = acquire_instance_lock(Path::new(&root))
            .await
            .expect("failed startup must release ownership");

        return;
    }

    // Arrange
    let root = tempfile::tempdir().expect("root");
    tokio::fs::create_dir_all(root.path().join(DB_DIR).join(DB_FILE))
        .await
        .expect("block database opening");

    // Act
    let status = tokio::process::Command::new(env::current_exe().expect("test binary"))
        .arg("--exact")
        .arg("tests::run_releases_instance_lock_after_database_open_failure")
        .env(DATABASE_FAILURE_CHILD_ENV, "1")
        .env("AGENTTY_ROOT", root.path())
        .status()
        .await
        .expect("startup process");

    // Assert
    assert!(status.success());
}

#[tokio::test]
async fn startup_from_a_deleted_directory_falls_back_to_the_filesystem_root() {
    if env::var_os(DELETED_CWD_CHILD_ENV).is_some() {
        // Arrange
        let deleted_directory = tempfile::tempdir().expect("doomed working directory");
        env::set_current_dir(deleted_directory.path()).expect("enter doomed directory");
        deleted_directory.close().expect("remove working directory");

        // Act
        let result = run(
            Cli {
                command: None,
                disable_telemetry: false,
                no_update: true,
                otlp_capture_content: false,
                otlp_endpoint: None,
                platform_url: DEFAULT_PLATFORM_URL.to_string(),
            },
            root_working_dir_runtime,
        )
        .await;

        // Assert
        result.expect("startup should use the filesystem root as its working directory");

        return;
    }

    // Arrange
    let root = tempfile::tempdir().expect("root");
    let stub_bin = root.path().join("stub-bin");
    fs::create_dir_all(&stub_bin).expect("stub bin directory");
    let codex_stub = stub_bin.join("codex");
    fs::write(&codex_stub, "#!/bin/sh\nexit 0\n").expect("codex stub");
    fs::set_permissions(&codex_stub, fs::Permissions::from_mode(0o750))
        .expect("executable codex stub");

    // Act
    let output = tokio::process::Command::new(env::current_exe().expect("test binary"))
        .args([
            "--exact",
            "tests::startup_from_a_deleted_directory_falls_back_to_the_filesystem_root",
        ])
        .env(DELETED_CWD_CHILD_ENV, "1")
        .env("AGENTTY_ROOT", root.path())
        .env("HOME", root.path())
        .env("PATH", format!("{}:/usr/bin:/bin", stub_bin.display()))
        .output()
        .await
        .expect("startup process");

    // Assert
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Builds the launch options the telemetry startup child reads from its
/// environment. The full launch offers the Platform tab, which contacts no
/// platform without a saved sign-in.
fn telemetry_child_cli() -> Cli {
    Cli {
        command: None,
        disable_telemetry: true,
        no_update: true,
        otlp_capture_content: env::var_os("AGENTTY_TEST_CAPTURE_CONTENT").is_some(),
        otlp_endpoint: env::var("AGENTTY_TEST_OTLP_ENDPOINT").ok(),
        platform_url: DEFAULT_PLATFORM_URL.to_string(),
    }
}

#[tokio::test]
async fn startup_runs_application_through_telemetry_wrapper() {
    if env::var_os(TELEMETRY_STARTUP_CHILD_ENV).is_some() {
        // Arrange / Act
        let error = run(telemetry_child_cli(), traced_closed_runtime)
            .await
            .expect_err("injected runtime failure");

        // Assert
        assert!(
            error
                .to_string()
                .contains("Failed to run terminal UI: terminal closed")
        );

        return;
    }

    // Arrange
    let root = tempfile::tempdir().expect("root");
    let stub_bin = root.path().join("stub-bin");
    fs::create_dir_all(&stub_bin).expect("stub bin directory");
    let codex_stub = stub_bin.join("codex");
    fs::write(&codex_stub, "#!/bin/sh\nexit 0\n").expect("codex stub");
    fs::set_permissions(&codex_stub, fs::Permissions::from_mode(0o750))
        .expect("executable codex stub");
    let child_path = format!("{}:/usr/bin:/bin", stub_bin.display());
    let mut installation_ids = BTreeSet::new();

    for (response_status, capture) in [
        (None, false),
        (Some(200), false),
        (Some(200), true),
        (Some(503), false),
    ] {
        let server = MockServer::start().await;
        let mut child = tokio::process::Command::new(env::current_exe().expect("test binary"));
        child
            .args([
                "--exact",
                "tests::startup_runs_application_through_telemetry_wrapper",
            ])
            .env(TELEMETRY_STARTUP_CHILD_ENV, "1")
            .env("AGENTTY_ROOT", root.path())
            .env("CI", "true")
            .env("HOME", root.path())
            .env("PATH", &child_path);
        if capture {
            child.env("AGENTTY_TEST_CAPTURE_CONTENT", "1");
        }
        if let Some(status) = response_status {
            Mock::given(wiremock::matchers::method("POST"))
                .respond_with(ResponseTemplate::new(status))
                .mount(&server)
                .await;
            child.env(
                "AGENTTY_TEST_OTLP_ENDPOINT",
                format!("{}/v1/traces", server.uri()),
            );
        }

        // Act
        let output = child.output().await.expect("startup process");

        // Assert
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert_eq!(
            stderr.contains("OTLP export failed: logs (HTTP 503) ×"),
            response_status == Some(503),
            "{stderr}"
        );
        assert_eq!(
            stderr.contains("traces (HTTP 503) ×"),
            response_status == Some(503),
            "{stderr}"
        );
        assert!(!stderr.contains(&server.uri()), "{stderr}");
        // The terminal UI states the routes in its status bar, never on
        // standard error.
        assert!(!stderr.contains("Telemetry: exporting"), "{stderr}");
        let requests = server.received_requests().await.expect("requests");
        assert_eq!(requests.is_empty(), response_status.is_none());
        let expected_events = if response_status.is_some() {
            vec![
                exported_event(
                    "agentty_failure",
                    &[
                        ("ci", "true"),
                        ("failure_category", "terminal"),
                        ("interactive", "false"),
                        ("stage", "runtime"),
                    ],
                ),
                exported_event(
                    "agentty_launch",
                    &[("ci", "true"), ("interactive", "false")],
                ),
            ]
        } else {
            Vec::new()
        };
        assert_eq!(exported_events(&requests), expected_events);
        installation_ids.extend(exported_user_ids(&requests));
        if response_status == Some(200) {
            assert_startup_trace(&exported_spans(&requests));
        }
    }
    let installation_id = installation_ids
        .pop_first()
        .flatten()
        .expect("exported installation ID");
    assert!(installation_ids.is_empty(), "every batch shares one ID");
    assert!(Uuid::parse_str(&installation_id).is_ok());
}

/// Exported span names with their span and parent span identifiers and
/// attribute keys.
type ExportedSpan = (String, Vec<u8>, Vec<u8>, Vec<String>);

/// Returns every span exported to the traces path.
fn exported_spans(requests: &[Request]) -> Vec<ExportedSpan> {
    requests
        .iter()
        .filter(|request| request.url.path() == "/v1/traces")
        .flat_map(|request| {
            ExportTraceServiceRequest::decode(request.body.as_slice())
                .expect("OTLP traces")
                .resource_spans
        })
        .flat_map(|resource| resource.scope_spans)
        .flat_map(|scope| scope.spans)
        .map(|span| {
            let keys = span
                .attributes
                .into_iter()
                .map(|attribute| attribute.key)
                .collect();

            (span.name, span.span_id, span.parent_span_id, keys)
        })
        .collect()
}

/// Asserts startup exported one root `app.startup` trace that records the
/// database open time and whose phases nest beneath it.
fn assert_startup_trace(spans: &[ExportedSpan]) {
    let find = |name: &str| {
        spans
            .iter()
            .find(|(span_name, _, _, _)| span_name == name)
            .expect("exported startup span")
    };
    let (_, startup_id, startup_parent, startup_keys) = find("app.startup");
    assert!(startup_parent.is_empty(), "startup is a root");
    assert!(startup_keys.iter().any(|key| key == "agentty.db.open_ms"));
    for phase in ["project.load", "sessions.load"] {
        assert_eq!(&find(phase).2, startup_id, "`{phase}` parent");
    }
}

/// Returns the string `user.id` resource attribute of every exported trace
/// and log batch, or `None` for a batch without one.
fn exported_user_ids(requests: &[Request]) -> Vec<Option<String>> {
    requests
        .iter()
        .flat_map(|request| match request.url.path() {
            "/v1/logs" => ExportLogsServiceRequest::decode(request.body.as_slice())
                .expect("OTLP logs")
                .resource_logs
                .into_iter()
                .filter_map(|resource| resource.resource)
                .collect::<Vec<_>>(),
            _ => ExportTraceServiceRequest::decode(request.body.as_slice())
                .expect("OTLP traces")
                .resource_spans
                .into_iter()
                .filter_map(|resource| resource.resource)
                .collect(),
        })
        .map(|resource| {
            resource
                .attributes
                .into_iter()
                .find(|attribute| attribute.key == "user.id")
                .and_then(|attribute| attribute.value)
                .and_then(|value| match value.value {
                    Some(any_value::Value::StringValue(user_id)) => Some(user_id),
                    _ => None,
                })
        })
        .collect()
}

/// An exported event name with its sorted event-specific attributes.
type ExportedEvent = (String, Vec<(String, String)>);

/// Returns the distinct exported usage events, without the properties shared
/// by every event. Rejected exports are retried, so duplicates are dropped.
fn exported_events(requests: &[Request]) -> Vec<ExportedEvent> {
    let mut events: Vec<ExportedEvent> = requests
        .iter()
        .filter(|request| request.url.path() == "/v1/logs")
        .flat_map(|request| {
            ExportLogsServiceRequest::decode(request.body.as_slice())
                .expect("OTLP logs")
                .resource_logs
        })
        .flat_map(|resource| resource.scope_logs)
        .flat_map(|scope| scope.log_records)
        .map(|record| {
            let mut attributes: Vec<(String, String)> = record
                .attributes
                .into_iter()
                .filter(|attribute| {
                    !["app_source", "app_version", "install_method"]
                        .contains(&attribute.key.as_str())
                })
                .map(|attribute| {
                    let value = match attribute.value.and_then(|value| value.value) {
                        Some(any_value::Value::StringValue(value)) => value,
                        value => format!("{value:?}"),
                    };

                    (attribute.key, value)
                })
                .collect();
            attributes.sort();

            (record.event_name, attributes)
        })
        .collect();
    events.sort();
    events.dedup();

    events
}

fn exported_event(name: &str, attributes: &[(&str, &str)]) -> ExportedEvent {
    (
        name.to_string(),
        attributes
            .iter()
            .map(|&(key, value)| (key.to_string(), value.to_string()))
            .collect(),
    )
}
