//! The `ag-sync` binary as a process: configuration from flags and
//! environment variables, the probe, the token check, an MCP call, content-free
//! structured logs, startup failures, stop signals, the embedding models, and
//! a record in `SQLite` and Postgres that outlives the process. The Postgres
//! test creates a database of its own on the server that
//! `container/test-db.sh start` runs; without it, it fails.

mod support;

use std::net::TcpListener;
use std::sync::Arc;

use ag_sync::store::postgres::PostgresStore;
use ag_sync::store::sqlite::SqliteStore;
use serde_json::json;
use support::{
    PROJECT, Server, TestDatabase, TestResult, all_text, command, create_task, get, log_lines, mcp,
    run_to_completion, seed, tool_text,
};
use tempfile::TempDir;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A token that no store holds, in the form tokens have.
const UNKNOWN_TOKEN: &str = "ags_0000000000000000000000000000000000000000000000000000000000000000";

#[tokio::test]
async fn an_in_memory_service_serves_the_probe_refuses_anonymous_calls_and_stops_on_a_signal()
-> TestResult {
    // Arrange
    let mut server = Server::start(
        &[
            "--stale-after",
            "60",
            "--in-memory",
            "--embedding-model",
            "off",
        ],
        &[],
    )?;
    let address = server.listening_address()?;

    // Act
    let health = get(address, "/healthz").await?;
    let anonymous = mcp(address, PROJECT, None, "project_context", &json!({})).await?;
    let unknown = mcp(
        address,
        PROJECT,
        Some(UNKNOWN_TOKEN),
        "project_context",
        &json!({}),
    )
    .await?;
    server.signal("TERM")?;
    let received = server.log_line("stop signal received")?;
    server.log_line("ag-sync stopped")?;
    let status = server.exit_status()?;

    // Assert
    assert_eq!((health.status, health.body.as_str()), (200, "ok"));
    assert_eq!(anonymous.status, 401);
    assert_eq!(unknown.status, 401);
    assert_eq!(received["fields"]["signal"], "SIGTERM");
    assert!(status.success(), "exit status: {status}");
    let logs = server.all_logs();
    assert!(logs.contains("store is in memory"), "{logs}");
    assert!(!logs.contains(UNKNOWN_TOKEN), "{logs}");

    Ok(())
}

#[tokio::test]
async fn an_interrupt_stops_a_service_configured_by_environment() -> TestResult {
    // Arrange
    let mut server = Server::start(
        &[],
        &[
            ("SYNC_STALE_AFTER", "120"),
            ("SYNC_IN_MEMORY", "true"),
            ("SYNC_EMBEDDING_MODEL", "fake"),
        ],
    )?;
    let address = server.listening_address()?;
    server.log_line("embedding tasks")?;

    // Act
    server.signal("INT")?;
    let received = server.log_line("stop signal received")?;
    server.log_line("ag-sync stopped")?;
    let status = server.exit_status()?;

    // Assert
    assert!(address.ip().is_loopback());
    assert_eq!(received["fields"]["signal"], "SIGINT");
    assert!(status.success(), "exit status: {status}");

    Ok(())
}

#[tokio::test]
async fn a_sqlite_file_keeps_the_record_across_a_restart() -> TestResult {
    // Arrange
    let directory = TempDir::new()?;
    let file = directory.path().join("sync.db");
    let store = Arc::new(SqliteStore::open(&file).await?);
    let token = seed(store).await?;
    let file = file.to_str().ok_or("a UTF-8 path")?;

    // Act and assert
    keeps_its_record(&["--sqlite", file], &token).await
}

#[tokio::test]
async fn a_postgres_database_keeps_the_record_across_a_restart() -> TestResult {
    // Arrange
    let database = TestDatabase::create().await?;
    let store = Arc::new(PostgresStore::connect_with(database.options()?).await?);
    let token = seed(Arc::clone(&store) as _).await?;
    store.close().await;
    let url = database.url();

    // Act and assert
    let kept = keeps_its_record(&["--database-url", &url], &token).await;
    database.remove().await?;
    kept
}

/// Starts the service on the store `flags` name, files a task through MCP,
/// stops the service, starts it again on the same store, and finds the task.
async fn keeps_its_record(flags: &[&str], token: &str) -> TestResult {
    let title = "Title of a task that must not be logged";
    let mut arguments = flags.to_vec();
    arguments.extend(["--embedding-model", "off"]);
    let mut first = Server::start(&arguments, &[])?;
    let address = first.listening_address()?;
    let number = create_task(address, token, title).await?;
    let first_status = first.stop()?;
    let mut second = Server::start(&arguments, &[])?;
    let address = second.listening_address()?;

    let read = mcp(
        address,
        PROJECT,
        Some(token),
        "get_task",
        &json!({ "number": number }),
    )
    .await?;
    let found = tool_text(&read)?;
    let second_status = second.stop()?;

    assert!(first_status.success() && second_status.success());
    assert!(found.contains(title), "{found}");
    let logs = format!("{}\n{}", first.all_logs(), second.all_logs());
    assert!(logs.contains("tool called"), "{logs}");
    let logged = [title, token, "Brief of the task"]
        .iter()
        .any(|content| logs.contains(content));
    assert!(!logged, "the logs carry content that must not be logged");

    Ok(())
}

#[test]
fn no_store_or_several_stores_fail_before_listening_with_a_logged_reason() -> TestResult {
    // Arrange
    let none = command(&["serve"], &[]);
    let several = command(&["serve", "--in-memory", "--sqlite", "sync.db"], &[]);

    // Act
    let outputs = [run_to_completion(none)?, run_to_completion(several)?];

    // Assert
    for (output, expected) in outputs
        .iter()
        .zip(["no store is configured", "more than one store"])
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(output.status.code(), Some(1));
        assert!(stdout.contains(expected), "{stdout}");
        assert!(!stdout.contains("listening"), "{stdout}");
    }

    Ok(())
}

#[test]
fn an_invalid_value_fails_with_a_usage_error_naming_the_flag() -> TestResult {
    // Arrange
    let flag = command(&["serve", "--in-memory", "--stale-after", "0"], &[]);
    let variable = command(&["serve", "--in-memory"], &[("SYNC_STALE_AFTER", "0")]);

    // Act
    let outputs = [run_to_completion(flag)?, run_to_completion(variable)?];

    // Assert
    for output in outputs {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2));
        assert!(stderr.contains("--stale-after <SECONDS>"), "{stderr}");
        assert_eq!(output.stdout, Vec::<u8>::new());
    }

    Ok(())
}

#[test]
fn a_taken_listener_address_fails_with_a_logged_reason() -> TestResult {
    // Arrange
    let taken = TcpListener::bind("127.0.0.1:0")?;
    let address = taken.local_addr()?.to_string();
    let command = command(&["serve", "--in-memory", "--listen", &address], &[]);

    // Act
    let output = run_to_completion(command)?;

    // Assert
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(1));
    assert!(stdout.contains("ag-sync failed"), "{stdout}");
    assert!(stdout.contains("in use"), "{stdout}");

    Ok(())
}

#[test]
fn a_store_that_cannot_be_opened_fails_without_printing_the_database_url() -> TestResult {
    // Arrange
    let directory = TempDir::new()?;
    let blocked = directory.path().to_str().ok_or("a UTF-8 path")?;
    let password = "pw-that-must-not-be-printed";
    let unparsable = format!("mysql://sync:{password}@db.example.invalid/sync");
    let commands = [
        command(&["serve", "--sqlite", blocked], &[]),
        command(&["serve"], &[("SYNC_DATABASE_URL", &unparsable)]),
    ];

    // Act
    let outputs = commands.map(run_to_completion);

    // Assert
    for output in outputs {
        let output = output?;
        let text = all_text(&output);
        assert_eq!(output.status.code(), Some(1), "{text}");
        assert!(text.contains("ag-sync failed"), "{text}");
        assert!(!text.contains(password), "{text}");
        assert!(!text.contains("listening"), "{text}");
    }

    Ok(())
}

#[test]
fn an_empty_embedding_model_fails_before_listening() -> TestResult {
    // Arrange
    let command = command(&["serve", "--in-memory"], &[("SYNC_EMBEDDING_MODEL", "")]);

    // Act
    let output = run_to_completion(command)?;

    // Assert
    let failure = log_lines(&String::from_utf8(output.stdout)?)?
        .into_iter()
        .find(|line| line["fields"]["message"] == "ag-sync failed")
        .ok_or("no failure log line")?;
    assert_eq!(output.status.code(), Some(1));
    assert!(
        failure["fields"]["error"]
            .as_str()
            .is_some_and(|error| error.starts_with("SYNC_EMBEDDING_MODEL is empty")),
        "{failure}"
    );

    Ok(())
}

#[tokio::test]
async fn the_local_model_without_its_files_leaves_the_service_serving() -> TestResult {
    // Arrange
    let directory = TempDir::new()?;
    let models = directory.path().to_str().ok_or("a UTF-8 path")?;
    let mut server = Server::start(&["--in-memory", "--model-dir", models], &[])?;
    let address = server.listening_address()?;

    // Act
    let failure = server.log_line("the embedding model did not load: run `ag-sync model fetch`")?;
    let health = get(address, "/healthz").await?;
    let status = server.stop()?;

    // Assert
    assert_eq!(failure["level"], "ERROR");
    assert_eq!(failure["fields"]["error"], "tokenizer.json is missing");
    assert_eq!(health.status, 200);
    assert!(status.success(), "exit status: {status}");

    Ok(())
}

#[tokio::test]
async fn a_remote_embedding_model_embeds_a_new_task_with_its_key_and_logs_no_text_or_key()
-> TestResult {
    // Arrange
    let key = "sk-embedding-key-of-the-test";
    let remote = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .and(header("authorization", format!("Bearer {key}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{ "index": 0, "embedding": [1.0, 0.0, 0.0, 0.0] }],
            "usage": { "prompt_tokens": 3 }
        })))
        .mount(&remote)
        .await;
    let base_url = format!("{}/v1", remote.uri());
    let directory = TempDir::new()?;
    let file = directory.path().join("sync.db");
    let token = seed(Arc::new(SqliteStore::open(&file).await?)).await?;
    let environment = [
        ("SYNC_SQLITE", file.to_str().ok_or("a UTF-8 path")?),
        ("SYNC_EMBEDDING_MODEL", "openai-compatible/test-embed"),
        ("SYNC_EMBEDDING_BASE_URL", base_url.as_str()),
        ("SYNC_EMBEDDING_DIMENSIONS", "4"),
        ("SYNC_EMBEDDING_MAX_INPUT_TOKENS", "512"),
        ("SYNC_EMBEDDING_API_KEY", key),
    ];
    let mut server = Server::start(&[], &environment)?;
    let address = server.listening_address()?;
    let title = "Embed the secret plan";

    // Act
    create_task(address, &token, title).await?;
    let round = server.log_line("embedding round ended")?;
    let status = server.stop()?;

    // Assert
    assert!(status.success(), "exit status: {status}");
    assert!(
        round["fields"]["round"]
            .as_str()
            .is_some_and(|round| round.contains("embedded: ")),
        "{round}"
    );
    let requests = remote.received_requests().await.unwrap_or_default();
    assert!(!requests.is_empty());
    assert!(
        requests
            .iter()
            .any(|request| String::from_utf8_lossy(&request.body).contains(title)),
        "no request carried the task's text"
    );
    let logs = server.all_logs();
    assert!(logs.contains("openai-compatible/test-embed@1"), "{logs}");
    let logged = [key, title, "Brief of the task", token.as_str()]
        .iter()
        .any(|secret| logs.contains(secret));
    assert!(!logged, "the logs carry content that must not be logged");

    Ok(())
}

#[tokio::test]
async fn model_fetch_refuses_a_download_that_differs_from_the_pinned_checksums() -> TestResult {
    // Arrange
    let mirror = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("not the model"))
        .mount(&mirror)
        .await;
    let directory = TempDir::new()?;
    let models = directory.path().join("models");
    let models = models.to_str().ok_or("a UTF-8 path")?;
    let mirror = mirror.uri();

    // Act
    let output = run_to_completion(command(
        &["model", "fetch", "--source", &mirror, "--model-dir", models],
        &[],
    ))?;

    // Assert
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(1));
    assert!(stdout.contains("does not match its checksum"), "{stdout}");
    assert!(!directory.path().join("models").exists());

    Ok(())
}

#[test]
fn a_refused_url_is_never_quoted() -> TestResult {
    // Arrange
    let password = "pw-that-must-not-be-printed";
    let url = format!("https://sync:{password}@mirror.example.invalid/v1");
    let source = format!("http://sync:{password}@mirror.example.invalid");
    let commands = [
        command(&["model", "fetch", "--source", &source], &[]),
        command(&["model", "fetch"], &[("SYNC_MODEL_SOURCE", &source)]),
        command(
            &["serve", "--in-memory", "--embedding-base-url", &url],
            &[("SYNC_EMBEDDING_MODEL", "openai-compatible/nomic")],
        ),
    ];

    // Act
    let outputs = commands.map(run_to_completion);

    // Assert
    for output in outputs {
        let output = output?;
        let text = all_text(&output);
        assert_eq!(output.status.code(), Some(1), "{text}");
        assert!(text.contains("ag-sync failed"), "{text}");
        assert!(!text.contains(password), "{text}");
    }

    Ok(())
}
