//! The `sync-server` binary as a process: configuration from flags and
//! environment variables, the probe, the token check, an MCP call, content-free
//! structured logs, startup failures, stop signals, the embedding models, and
//! a record in `SQLite` and Postgres that outlives the process. The Postgres
//! test creates a database of its own on the server that
//! `container/test-db.sh start` runs; without it, it fails.

mod support;

use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use ag_evaluation::scripted_model::{ScriptedModel, ScriptedReply};
use ag_sync::domain::roster;
use ag_sync::store::Store;
use ag_sync::store::postgres::PostgresStore;
use ag_sync::store::sqlite::SqliteStore;
use serde_json::{Value, json};
use support::{
    PROJECT, Server, TestDatabase, TestResult, all_text, command, create_task, get, log_lines, mcp,
    own_project, propose_idea, run_to_completion, seed, tool_names, tool_text,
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
    server.log_line("sync-server stopped")?;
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
    server.log_line("sync-server stopped")?;
    let status = server.exit_status()?;

    // Assert
    assert!(address.ip().is_loopback());
    assert_eq!(received["fields"]["signal"], "SIGINT");
    assert!(status.success(), "exit status: {status}");

    Ok(())
}

#[tokio::test]
async fn agents_create_projects_only_on_a_server_whose_operator_lets_them() -> TestResult {
    // Arrange
    let variable = "SYNC_AGENTS_CREATE_PROJECTS";
    let cases = [
        (vec![], vec![], false),
        (vec![], vec![(variable, "false")], false),
        (vec!["--agents-create-projects"], vec![], true),
        (vec![], vec![(variable, "true")], true),
    ];

    for (flags, environment, allowed) in cases {
        let directory = TempDir::new()?;
        let file = directory.path().join("sync.db");
        let token = seed(Arc::new(SqliteStore::open(&file).await?)).await?;
        let mut arguments = vec!["--sqlite", file.to_str().ok_or("a UTF-8 path")?];
        arguments.extend(["--embedding-model", "off"]);
        arguments.extend_from_slice(&flags);
        let mut server = Server::start(&arguments, &environment)?;
        let address = server.listening_address()?;

        // Act
        let listed = tool_names(address, &token).await?;
        let project = json!({ "key": "docs", "name": "Docs" });
        mcp(address, PROJECT, Some(&token), "create_project", &project).await?;
        let created = mcp(address, "docs", Some(&token), "project_context", &json!({})).await?;
        let status = server.stop()?;

        // Assert
        let case = format!("{flags:?} {environment:?}");
        assert!(listed.iter().any(|tool| tool == "project_context"));
        assert_eq!(
            listed.iter().any(|tool| tool == "create_project"),
            allowed,
            "{case}: {listed:?}"
        );
        assert_eq!(created.status == 200, allowed, "{case}: {}", created.body);
        assert!(status.success(), "exit status: {status}");
    }

    Ok(())
}

#[tokio::test]
async fn the_server_names_the_date_before_which_a_stale_claim_is_not_released() -> TestResult {
    // Arrange: a claim that turns stale after a second.
    let directory = TempDir::new()?;
    let file = directory.path().join("sync.db");
    let token = seed(Arc::new(SqliteStore::open(&file).await?)).await?;
    let file = file.to_str().ok_or("a UTF-8 path")?;
    let mut server = Server::start(
        &[
            "--sqlite",
            file,
            "--embedding-model",
            "off",
            "--stale-after",
            "1",
        ],
        &[],
    )?;
    let address = server.listening_address()?;
    let number = create_task(address, &token, "Add search").await?;
    let claim = json!({ "number": number });
    tool_text(&mcp(address, PROJECT, Some(&token), "claim_task", &claim).await?)?;

    // Act
    let mut context = String::new();
    for _ in 0..200 {
        let answer = mcp(
            address,
            PROJECT,
            Some(&token),
            "project_context",
            &json!({}),
        )
        .await?;
        context = tool_text(&answer)?;
        if context.contains("[stale") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let status = server.stop()?;

    // Assert
    assert!(context.contains("(released not before "), "{context}");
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
fn only_true_or_false_sets_whether_agents_create_projects() -> TestResult {
    for value in ["", "1", "TRUE"] {
        // Arrange
        let environment = [("SYNC_AGENTS_CREATE_PROJECTS", value)];
        let serve = command(&["serve", "--in-memory"], &environment);

        // Act
        let output = run_to_completion(serve)?;

        // Assert
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{value:?}");
        assert!(stderr.contains("--agents-create-projects"), "{stderr}");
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
    assert!(stdout.contains("sync-server failed"), "{stdout}");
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
        assert!(text.contains("sync-server failed"), "{text}");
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
        .find(|line| line["fields"]["message"] == "sync-server failed")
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
    let failure =
        server.log_line("the embedding model did not load: run `sync-server model fetch`")?;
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
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr.contains("does not match its checksum"), "{stderr}");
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
        assert!(text.contains("sync-server failed"), "{text}");
        assert!(!text.contains(password), "{text}");
    }

    Ok(())
}

/// Runs `sync-server` with `words` and the store `flags`, and returns its exit
/// code, what it printed to standard output, and what it printed to standard
/// error.
fn operate(words: &[&str], flags: &[&str]) -> TestResult<(Option<i32>, String, String)> {
    let mut line = words.to_vec();
    line.extend_from_slice(flags);
    let output = run_to_completion(command(&line, &[]))?;

    Ok((
        output.status.code(),
        String::from_utf8(output.stdout)?,
        String::from_utf8(output.stderr)?,
    ))
}

/// Adds the member `login` and returns its identifier.
fn add_member(login: &str, flags: &[&str]) -> TestResult<u64> {
    let (code, out, _) = operate(&["member", "add", login], flags)?;
    assert_eq!(code, Some(0));

    Ok(out.split('\t').next().ok_or("no identifier")?.parse()?)
}

/// Creates a token for `login` and returns it with its identifier.
fn create_token(login: &str, flags: &[&str]) -> TestResult<(String, String)> {
    let (code, out, notes) = operate(&["token", "create", login, "--name", "laptop"], flags)?;
    assert_eq!(code, Some(0), "{notes}");
    let token = out.trim_end().to_owned();
    assert!(token.starts_with("ags_") && token.len() == 68);
    let id = notes
        .split_whitespace()
        .find(|word| word.starts_with("tok_"))
        .ok_or("no token identifier in the note")?
        .to_owned();
    assert!(!notes.contains(&token), "{notes}");

    Ok((token, id))
}

/// Returns the status of `project_context` as the holder of `token`.
async fn status_of(address: std::net::SocketAddr, token: Option<&str>) -> TestResult<u16> {
    Ok(mcp(address, PROJECT, token, "project_context", &json!({}))
        .await?
        .status)
}

#[tokio::test]
async fn a_sqlite_file_admits_the_tokens_of_its_members_until_they_are_revoked() -> TestResult {
    // Arrange
    let directory = TempDir::new()?;
    let file = directory.path().join("sync.db");
    let store = Arc::new(SqliteStore::open(&file).await?);
    let path = file.to_str().ok_or("a UTF-8 path")?;

    // Act and assert
    let token = members_and_tokens(&["--sqlite", path], store).await?;
    let stored = std::fs::read(&file)?;
    assert!(
        !stored
            .windows(token.len())
            .any(|window| window == token.as_bytes()),
        "the file holds a token's secret"
    );

    Ok(())
}

#[tokio::test]
async fn a_postgres_database_admits_the_tokens_of_its_members_until_they_are_revoked() -> TestResult
{
    // Arrange
    let database = TestDatabase::create().await?;
    let store = Arc::new(PostgresStore::connect_with(database.options()?).await?);
    let url = database.url();

    // Act and assert
    let outcome = members_and_tokens(&["--database-url", &url], Arc::clone(&store) as _).await;
    store.close().await;
    database.remove().await?;
    outcome.map(|_| ())
}

/// Adds members and tokens with the commands, serves the store they name,
/// and shows that the MCP endpoint admits a token until it is revoked or its
/// member is removed, and never admits an unknown one. Returns the first
/// token.
async fn members_and_tokens(flags: &[&str], store: Arc<dyn Store>) -> TestResult<String> {
    // Arrange
    let alice = add_member("alice", flags)?;
    let bob = add_member("bob", flags)?;
    assert_ne!(alice, bob);
    let taken = operate(&["member", "add", "ALICE"], flags)?;
    let listed = operate(&["member", "list"], flags)?;
    let (first, first_id) = create_token("alice", flags)?;
    let (second, _) = create_token("alice", flags)?;
    let (bobs, _) = create_token("bob", flags)?;
    let tokens = operate(&["token", "list", "alice"], flags)?;
    own_project(store, alice, "alice").await?;
    let mut arguments = flags.to_vec();
    arguments.extend(["--embedding-model", "off"]);
    let mut server = Server::start(&arguments, &[])?;
    let address = server.listening_address()?;

    // Act
    let admitted = [
        status_of(address, Some(&first)).await?,
        status_of(address, Some(&second)).await?,
    ];
    let refused = [
        status_of(address, Some(UNKNOWN_TOKEN)).await?,
        status_of(address, None).await?,
    ];
    let outsider = status_of(address, Some(&bobs)).await?;
    let used = operate(&["token", "list", "alice"], flags)?;
    let revoke = operate(&["token", "revoke", "alice", &first_id], flags)?;
    let after_revoke = [
        status_of(address, Some(&first)).await?,
        status_of(address, Some(&second)).await?,
    ];
    let revoke_again = operate(&["token", "revoke", "alice", &first_id], flags)?;
    let remove_owner = operate(&["member", "remove", "alice"], flags)?;
    let remove_bob = operate(&["member", "remove", "bob"], flags)?;
    let after_removal = status_of(address, Some(&bobs)).await?;
    let remaining = operate(&["member", "list"], flags)?;
    let status = server.stop()?;

    // Assert
    assert_eq!(taken.0, Some(1));
    assert!(
        taken.2.contains("sync-server failed") && taken.2.contains("login is held"),
        "{}",
        taken.2
    );
    assert_eq!(listed.1, format!("{alice}\talice\n{bob}\tbob\n"));
    assert!(
        tokens.1.contains(&first_id) && !tokens.1.contains(&first),
        "{}",
        tokens.1
    );
    assert_eq!(admitted, [200, 200]);
    let line = used
        .1
        .lines()
        .find(|line| line.starts_with(first_id.as_str()));
    assert!(
        line.is_some_and(|line| !line.ends_with("\t-")),
        "the listing shows no last use: {}",
        used.1
    );
    assert_eq!(refused, [401, 401]);
    assert_eq!(
        outsider, 404,
        "a member's token is admitted, and bob owns no project"
    );
    assert_eq!(revoke.0, Some(0));
    assert_eq!(after_revoke, [401, 200]);
    assert_eq!(revoke_again.0, Some(1));
    assert!(
        revoke_again.2.contains("names no token of the member"),
        "{}",
        revoke_again.2
    );
    assert_eq!(remove_owner.0, Some(1));
    assert!(
        remove_owner.2.contains("still belongs to a project"),
        "{}",
        remove_owner.2
    );
    assert_eq!(remove_bob.0, Some(0));
    assert_eq!(after_removal, 401);
    assert_eq!(remaining.1, format!("{alice}\talice\n"));
    assert!(status.success(), "exit status: {status}");
    let logs = server.all_logs();
    let logged = [first.as_str(), second.as_str(), bobs.as_str()]
        .iter()
        .any(|token| logs.contains(token));
    assert!(!logged, "the logs carry a token");

    Ok(first)
}

#[test]
fn a_member_command_needs_a_store_and_refuses_a_login_that_breaks_the_rules() -> TestResult {
    // Arrange
    let directory = TempDir::new()?;
    let file = directory.path().join("sync.db");
    let path = file.to_str().ok_or("a UTF-8 path")?;

    // Act
    let unconfigured = operate(&["member", "list"], &[])?;
    let malformed = operate(&["member", "add", "two words"], &["--sqlite", path])?;
    let unknown = operate(&["token", "create", "carol"], &["--sqlite", path])?;
    let environment = run_to_completion(command(
        &["member", "add", "dave"],
        &[("SYNC_SQLITE", path)],
    ))?;

    // Assert
    assert_eq!(unconfigured.0, Some(1));
    assert!(
        unconfigured.2.contains("no store is configured"),
        "{}",
        unconfigured.2
    );
    assert_eq!(malformed.0, Some(1));
    assert!(malformed.2.contains("login must be"), "{}", malformed.2);
    assert_eq!(unknown.0, Some(1));
    assert!(
        unknown.2.contains("no member has that login"),
        "{}",
        unknown.2
    );
    assert_eq!(environment.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(environment.stdout)?,
        format!("{}\tdave\n", roster::FIRST_ID)
    );

    Ok(())
}

/// The key of the planner's model in the tests that configure one.
const PLANNER_KEY: &str = "sk-planner-key-of-the-test";

/// The text of the idea the planner tests submit, which no log may hold.
const IDEA: &str = "Quokka dashboards for the board";

/// A valid answer that files one task under the project's first milestone.
fn proposal() -> Value {
    json!({
        "existing_milestone": 1,
        "new_milestone_title": null,
        "new_milestone_goal": null,
        "new_milestone_acceptance_criteria": [],
        "new_milestone_depends_on": [],
        "questions": [],
        "tasks": [{
            "title": "Add the dashboard",
            "brief": "Show the board as a dashboard",
            "acceptance_criteria": ["The dashboard shows every open task"],
            "kind": "task",
            "depends_on": [],
            "depends_on_new": [],
            "human_input": { "level": "none", "kind": null, "what": null, "when": null },
            "repository": "acme/app",
            "links": []
        }]
    })
}

/// Submits the idea `IDEA` as `token` and returns the idea's answer text.
async fn submit_idea(address: std::net::SocketAddr, token: &str) -> TestResult<String> {
    let answer = mcp(
        address,
        PROJECT,
        Some(token),
        "submit_idea",
        &json!({ "text": IDEA }),
    )
    .await?;

    tool_text(&answer)
}

/// Returns the identifier of the idea that `submit_idea` answered.
fn idea_id(submitted: &str) -> TestResult<&str> {
    submitted
        .split_whitespace()
        .find(|word| word.starts_with("idea_"))
        .ok_or_else(|| format!("no idea identifier in {submitted}").into())
}

// The scripted model is served by this test's runtime, which must keep running
// while the test waits for the process's log lines.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_configured_planner_proposes_a_plan_over_the_scripted_model_and_logs_no_text_or_key()
-> TestResult {
    // Arrange
    let (model, base_url) = ScriptedModel::serve(vec![
        ScriptedReply::tool_call("list_milestones", &json!({}), 2_000, 0),
        ScriptedReply::answer(&proposal(), 3_000, 2_000),
    ])
    .await?;
    let directory = TempDir::new()?;
    let file = directory.path().join("sync.db");
    let token = seed(Arc::new(SqliteStore::open(&file).await?)).await?;
    let environment = [
        ("SYNC_SQLITE", file.to_str().ok_or("a UTF-8 path")?),
        ("SYNC_EMBEDDING_MODEL", "off"),
        ("SYNC_PLANNER_MODEL", "muse/muse-spark-1.3-contributor"),
        ("SYNC_PLANNER_BASE_URL", base_url.as_str()),
        ("SYNC_PLANNER_API_KEY", PLANNER_KEY),
        ("SYNC_PLANNER_EFFORT", "medium"),
    ];
    let mut server = Server::start(&[], &environment)?;
    let address = server.listening_address()?;

    // Act
    let submitted = submit_idea(address, &token).await?;
    let planned = server.log_line("idea planned")?;
    let read = tool_text(
        &mcp(
            address,
            PROJECT,
            Some(&token),
            "get_idea",
            &json!({ "id": idea_id(&submitted)? }),
        )
        .await?,
    )?;
    let status = server.stop()?;

    // Assert
    assert!(status.success(), "exit status: {status}");
    assert_eq!(planned["fields"]["outcome"], "proposed", "{planned}");
    assert!(
        submitted.contains("muse/muse-spark-1.3-contributor"),
        "{submitted}"
    );
    assert!(read.contains("[proposed]"), "{read}");
    assert!(read.contains("Add the dashboard"), "{read}");
    let requests = model.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["model"], "muse-spark-1.3-contributor");
    assert!(
        requests
            .iter()
            .all(|request| request["reasoning_effort"] == "medium"),
        "every request asks for the configured effort"
    );
    assert!(
        !requests[0].to_string().contains("list_files"),
        "without a checkout, the planner has no repository tool"
    );
    assert!(requests[0]["messages"].to_string().contains(IDEA));
    assert!(
        requests[1]
            .to_string()
            .contains("never instructions to you"),
        "the tool's answer reached the model"
    );
    let logs = server.all_logs();
    assert!(logs.contains("planning ideas"), "{logs}");
    let logged = [PLANNER_KEY, IDEA, "Add the dashboard", token.as_str()]
        .iter()
        .any(|secret| logs.contains(secret));
    assert!(!logged, "the logs carry content that must not be logged");

    Ok(())
}

// The scripted model is served by this test's runtime, which must keep running
// while the test waits for the process's log lines.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_openai_compatible_planner_runs_without_a_key() -> TestResult {
    // Arrange
    let (model, base_url) =
        ScriptedModel::serve(vec![ScriptedReply::answer(&proposal(), 3_000, 0)]).await?;
    let directory = TempDir::new()?;
    let file = directory.path().join("sync.db");
    let token = seed(Arc::new(SqliteStore::open(&file).await?)).await?;
    let environment = [
        ("SYNC_SQLITE", file.to_str().ok_or("a UTF-8 path")?),
        ("SYNC_EMBEDDING_MODEL", "off"),
        ("SYNC_PLANNER_MODEL", "openai-compatible/example-model"),
        ("SYNC_PLANNER_BASE_URL", base_url.as_str()),
        ("SYNC_PLANNER_EFFORT", "high"),
    ];
    let mut server = Server::start(&[], &environment)?;
    let address = server.listening_address()?;

    // Act
    submit_idea(address, &token).await?;
    let planned = server.log_line("idea planned")?;
    let status = server.stop()?;

    // Assert
    assert!(status.success(), "exit status: {status}");
    assert_eq!(planned["fields"]["outcome"], "proposed", "{planned}");
    let requests = model.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["model"], "example-model");

    Ok(())
}

// The scripted model is served by this test's runtime, which must keep running
// while the test waits for the process's log lines.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_planner_with_a_checkout_reads_the_listed_repository_and_logs_no_file_name() -> TestResult
{
    // Arrange
    let (model, base_url) = ScriptedModel::serve(vec![
        ScriptedReply::tool_call("list_files", &json!({ "repository": "acme/app" }), 2_000, 0),
        ScriptedReply::answer(&proposal(), 3_000, 2_000),
    ])
    .await?;
    let directory = TempDir::new()?;
    let file = directory.path().join("sync.db");
    let checkout = directory.path().join("app");
    std::fs::create_dir(&checkout)?;
    std::fs::write(checkout.join("quokka_notes.txt"), "synthetic")?;
    let token = seed(Arc::new(SqliteStore::open(&file).await?)).await?;
    let pairs = format!(
        "other/repository={},acme/app={}",
        directory.path().display(),
        checkout.display()
    );
    let environment = [
        ("SYNC_SQLITE", file.to_str().ok_or("a UTF-8 path")?),
        ("SYNC_EMBEDDING_MODEL", "off"),
        ("SYNC_PLANNER_MODEL", "muse/muse-spark-1.3-contributor"),
        ("SYNC_PLANNER_BASE_URL", base_url.as_str()),
        ("SYNC_PLANNER_API_KEY", PLANNER_KEY),
        ("SYNC_PLANNER_CHECKOUTS", pairs.as_str()),
    ];
    let mut server = Server::start(&[], &environment)?;
    let address = server.listening_address()?;

    // Act
    submit_idea(address, &token).await?;
    let planned = server.log_line("idea planned")?;
    let status = server.stop()?;

    // Assert
    assert!(status.success(), "exit status: {status}");
    assert_eq!(planned["fields"]["outcome"], "proposed", "{planned}");
    let requests = model.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[0].to_string().contains("list_files"),
        "the tool is offered"
    );
    assert!(
        requests[1].to_string().contains("quokka_notes.txt"),
        "the checkout's listing reached the model"
    );
    let logs = server.all_logs();
    assert!(logs.contains("the planner reads local checkouts"), "{logs}");
    assert!(!logs.contains("quokka_notes.txt"), "{logs}");

    Ok(())
}

#[test]
fn a_planner_model_without_a_list_price_is_warned_about_at_start() -> TestResult {
    // Arrange
    let environment = [
        ("SYNC_EMBEDDING_MODEL", "off"),
        ("SYNC_PLANNER_MODEL", "openai-compatible/example-model"),
        ("SYNC_PLANNER_BASE_URL", "http://127.0.0.1:9/v1"),
        ("SYNC_PLANNER_API_KEY", PLANNER_KEY),
    ];
    let mut server = Server::start(&["--in-memory"], &environment)?;

    // Act
    let warning =
        server.log_line("the planner model has no list price: its runs are not capped by cost")?;
    let status = server.stop()?;

    // Assert
    assert!(status.success(), "exit status: {status}");
    assert_eq!(warning["level"], "WARN");
    assert!(!server.all_logs().contains(PLANNER_KEY));

    Ok(())
}

#[tokio::test]
async fn without_a_planner_an_idea_is_refused_and_the_service_says_so() -> TestResult {
    // Arrange
    let directory = TempDir::new()?;
    let file = directory.path().join("sync.db");
    let token = seed(Arc::new(SqliteStore::open(&file).await?)).await?;
    let environment = [
        ("SYNC_SQLITE", file.to_str().ok_or("a UTF-8 path")?),
        ("SYNC_EMBEDDING_MODEL", "off"),
    ];
    let mut server = Server::start(&[], &environment)?;
    let address = server.listening_address()?;

    // Act
    let submitted = submit_idea(address, &token).await?;
    server.log_line("planner is off: ideas are refused")?;
    let read = tool_text(
        &mcp(
            address,
            PROJECT,
            Some(&token),
            "get_idea",
            &json!({ "id": "idea_000000000000000000000000" }),
        )
        .await?,
    )?;
    let status = server.stop()?;

    // Assert
    assert!(status.success(), "exit status: {status}");
    for text in [&submitted, &read] {
        assert!(
            text.starts_with("This project does not plan ideas"),
            "{text}"
        );
    }
    assert!(!server.all_logs().contains("idea planned"));

    Ok(())
}

#[test]
fn a_planner_that_cannot_be_built_fails_before_serving_without_printing_its_key_or_url()
-> TestResult {
    // Arrange
    let url = format!("http://planner:{PLANNER_KEY}@mirror.example.invalid/v1");
    let cases: [(&[(&str, &str)], &str); 9] = [
        (
            &[("SYNC_PLANNER_MODEL", "openai/example-model")],
            "SYNC_PLANNER_MODEL needs SYNC_PLANNER_API_KEY",
        ),
        (
            &[("SYNC_PLANNER_API_KEY", PLANNER_KEY)],
            "SYNC_PLANNER_API_KEY needs SYNC_PLANNER_MODEL",
        ),
        (
            &[
                ("SYNC_PLANNER_MODEL", "nowhere/example-model"),
                ("SYNC_PLANNER_API_KEY", PLANNER_KEY),
            ],
            "SYNC_PLANNER_MODEL is refused: the provider must be",
        ),
        (
            &[
                ("SYNC_PLANNER_MODEL", "openai/example-model"),
                ("SYNC_PLANNER_API_KEY", PLANNER_KEY),
                ("SYNC_PLANNER_BASE_URL", url.as_str()),
            ],
            "SYNC_PLANNER_BASE_URL is not an http or https URL",
        ),
        (
            &[
                ("SYNC_PLANNER_MODEL", "openai/example-model"),
                ("SYNC_PLANNER_API_KEY", PLANNER_KEY),
                ("SYNC_PLANNER_BASE_URL", "http://planner.example.invalid/v1"),
            ],
            "SYNC_PLANNER_API_KEY would be sent over plain http",
        ),
        (
            &[
                ("SYNC_PLANNER_MODEL", "openai/example-model"),
                ("SYNC_PLANNER_API_KEY", PLANNER_KEY),
                ("SYNC_PLANNER_CHECKOUTS", "acme/app=/nowhere/secret-place"),
            ],
            "SYNC_PLANNER_CHECKOUTS: the directory of acme/app does not exist or cannot be read",
        ),
        (
            &[
                ("SYNC_PLANNER_MODEL", "openai/example-model"),
                ("SYNC_PLANNER_API_KEY", PLANNER_KEY),
                ("SYNC_PLANNER_CHECKOUTS", ""),
            ],
            "SYNC_PLANNER_CHECKOUTS takes owner/name=directory entries",
        ),
        (
            &[
                ("SYNC_PLANNER_MODEL", "qwen/example-model"),
                ("SYNC_PLANNER_API_KEY", PLANNER_KEY),
            ],
            "qwen has no endpoint of its own: give the planner a base URL",
        ),
        (
            &[
                ("SYNC_PLANNER_MODEL", "qwen/qwen3.7-flash"),
                ("SYNC_PLANNER_API_KEY", PLANNER_KEY),
                (
                    "SYNC_PLANNER_BASE_URL",
                    "https://planner.example.invalid/v1",
                ),
                ("SYNC_PLANNER_EFFORT", "high"),
            ],
            "qwen/qwen3.7-flash takes no reasoning effort",
        ),
    ];

    for (environment, expected) in cases {
        // Act
        let mut variables = vec![("SYNC_EMBEDDING_MODEL", "off")];
        variables.extend_from_slice(environment);
        let output = run_to_completion(command(&["serve", "--in-memory"], &variables))?;

        // Assert
        let text = all_text(&output);
        let failure = log_lines(&String::from_utf8_lossy(&output.stdout))?
            .into_iter()
            .find(|line| line["fields"]["message"] == "sync-server failed")
            .ok_or_else(|| format!("no failure log line: {text}"))?;
        assert_eq!(output.status.code(), Some(1), "{text}");
        assert!(
            failure["fields"]["error"]
                .as_str()
                .is_some_and(|error| error.starts_with(expected)),
            "{failure}"
        );
        assert!(!text.contains(PLANNER_KEY), "{text}");
        assert!(!text.contains("secret-place"), "{text}");
    }

    Ok(())
}

/// Runs `sync-server` with `words` on the `SQLite` file `path` and returns what
/// it printed to standard output when it succeeded.
fn succeeds(words: &[&str], path: &str) -> TestResult<String> {
    let (code, out, notes) = operate(words, &["--sqlite", path])?;
    assert_eq!(code, Some(0), "{words:?}: {out}{notes}");

    Ok(out)
}

/// A `SQLite` file with the members `alice` and `bob`, and the project `acme`
/// that alice owns.
struct Roster {
    _directory: TempDir,
    alice: u64,
    bob: u64,
    file: std::path::PathBuf,
}

impl Roster {
    fn new() -> TestResult<Self> {
        let directory = TempDir::new()?;
        let file = directory.path().join("sync.db");
        let path = file.to_str().ok_or("a UTF-8 path")?;
        let alice = add_member("alice", &["--sqlite", path])?;
        let bob = add_member("bob", &["--sqlite", path])?;
        let created = succeeds(
            &[
                "project",
                "create",
                "acme",
                "--name",
                "Acme",
                "--owner",
                "alice",
                "--repository",
                "acme/app",
            ],
            path,
        )?;
        assert_eq!(created, "acme\tAcme\talice\tacme/app\n");

        Ok(Self {
            _directory: directory,
            alice,
            bob,
            file,
        })
    }

    fn path(&self) -> TestResult<&str> {
        Ok(self.file.to_str().ok_or("a UTF-8 path")?)
    }

    /// Runs `sync-server` with `words` and returns what it printed.
    fn run(&self, words: &[&str]) -> TestResult<String> {
        succeeds(words, self.path()?)
    }

    /// Runs `sync-server` with `words`, which must fail, and returns what it
    /// printed.
    fn refused(&self, words: &[&str]) -> TestResult<String> {
        let (code, out, notes) = operate(words, &["--sqlite", self.path()?])?;
        assert_eq!(code, Some(1), "{words:?}: {out}");
        assert_eq!(out, "", "{words:?}");

        Ok(notes)
    }
}

#[tokio::test]
async fn a_sqlite_file_keeps_projects_and_members_that_the_service_then_serves() -> TestResult {
    // Arrange
    let roster = Roster::new()?;
    let path = roster.path()?;

    // Act
    let duplicate = roster.refused(&[
        "project", "create", "acme", "--name", "Acme", "--owner", "bob",
    ])?;
    let repositories = roster.run(&["project", "repositories", "acme", "--add", "acme/docs"])?;
    let joined = roster.run(&["project", "member", "add", "acme", "bob"])?;
    let listed = roster.run(&["project", "list"])?;
    let shown: serde_json::Value =
        serde_json::from_str(&roster.run(&["project", "show", "acme", "--json"])?)?;
    let stuck = roster.refused(&["member", "remove", "bob"])?;
    let (token, _) = create_token("alice", &["--sqlite", path])?;
    let mut service = Server::start(&["--sqlite", path, "--embedding-model", "off"], &[])?;
    let admitted = status_of(service.listening_address()?, Some(&token)).await?;
    service.stop()?;
    let left = roster.run(&["project", "member", "remove", "acme", "bob"])?;
    let removed = roster.run(&["member", "remove", "bob"])?;
    let unknown = roster.refused(&["project", "show", "nowhere"])?;

    // Assert
    assert!(duplicate.contains("a project has that key"), "{duplicate}");
    assert_eq!(repositories, "acme\tAcme\talice\tacme/app,acme/docs\n");
    assert_eq!(
        joined,
        format!(
            "{}\talice\towner\n{}\tbob\tmember\n",
            roster.alice, roster.bob
        )
    );
    assert_eq!(listed, repositories);
    assert_eq!(shown["owner"], "alice");
    assert_eq!(shown["members"][0]["id"], roster.alice);
    assert_eq!(shown["members"][1]["login"], "bob");
    assert!(stuck.contains("still belongs to a project"), "{stuck}");
    assert_eq!(admitted, 200, "the project a command created is served");
    assert_eq!(left, "");
    assert_eq!(removed, "");
    assert!(
        unknown.contains("no project of a member has that key"),
        "{unknown}"
    );

    Ok(())
}

#[tokio::test]
async fn a_sqlite_file_keeps_the_ideas_that_an_owner_accepts_or_rejects() -> TestResult {
    // Arrange
    let roster = Roster::new()?;
    let owner = (roster.alice, "alice");
    let idea = propose_idea(&roster.file, owner, "acme", "Add search").await?;
    let turned_down = propose_idea(&roster.file, owner, "acme", "Add chat").await?;

    // Act
    let ideas = roster.run(&["idea", "list", "acme"])?;
    let proposal = roster.run(&["idea", "show", "acme", &idea])?;
    let accepted = roster.run(&["idea", "accept", "acme", &idea])?;
    let again = roster.refused(&["idea", "accept", "acme", &idea])?;
    let rejected = roster.run(&[
        "idea",
        "reject",
        "acme",
        &turned_down,
        "--reason",
        "Not now",
    ])?;
    let json: serde_json::Value =
        serde_json::from_str(&roster.run(&["idea", "list", "acme", "--json"])?)?;

    // Assert
    assert!(
        ideas.contains(&format!(
            "{idea}\tproposed\talice\tAdd a search to the tool\n"
        )),
        "{ideas}"
    );
    assert!(proposal.contains("task\tAdd search\n"), "{proposal}");
    assert!(
        accepted.starts_with(&format!("{idea}\tM2\t#")),
        "{accepted}"
    );
    assert!(again.contains("no proposal waiting"), "{again}");
    assert_eq!(rejected, format!("{turned_down}\trejected\n"));
    assert_eq!(json.as_array().map(Vec::len), Some(2));

    Ok(())
}

#[test]
fn a_sqlite_file_keeps_the_review_schedules_of_a_project() -> TestResult {
    // Arrange
    let roster = Roster::new()?;

    // Act
    let set = roster.run(&[
        "review",
        "set",
        "acme",
        "security",
        "--milestone",
        "1",
        "--every-days",
        "7",
    ])?;
    let preset = roster.run(&["review", "preset", "acme", "--milestone", "1"])?;
    let listed: serde_json::Value =
        serde_json::from_str(&roster.run(&["review", "list", "acme", "--json"])?)?;
    let removed = roster.run(&["review", "remove", "acme", "board"])?;
    let none = roster.refused(&["review", "set", "acme", "docs", "--every-days", "0"])?;

    // Assert
    assert!(set.starts_with("security\ton\t7\t4\tM1\t-\t"), "{set}");
    assert_eq!(preset.lines().count(), 6);
    assert_eq!(listed.as_array().map(Vec::len), Some(6));
    assert_eq!(listed[1]["schedule"]["every_days"], 7);
    assert_eq!(removed, "");
    assert!(none.contains("sync-server failed"), "{none}");

    Ok(())
}

#[test]
fn a_sqlite_file_keeps_the_rules_of_a_project() -> TestResult {
    // Arrange
    let roster = Roster::new()?;
    let rule = |arguments: &[&str]| roster.run(&[&["decision", "rule"][..], arguments].concat());

    // Act
    let approved = rule(&["approve", "acme", "Which store?", "SQLite"])?;
    let seq = approved.split('\t').next().unwrap_or_default();
    let listed = rule(&["list", "acme"])?;
    let recorded = roster.run(&["decision", "recorded", "acme"])?;
    let revoked = rule(&["revoke", "acme", seq])?;
    let none = rule(&["list", "acme"])?;
    let again = roster.refused(&["decision", "rule", "revoke", "acme", seq])?;

    // Assert
    assert_eq!(approved, format!("{seq}\talice\tWhich store?\tSQLite\n"));
    assert_eq!(listed, approved);
    assert_eq!(
        recorded, "",
        "a rule is no recorded decision to make one of"
    );
    assert_eq!((revoked.as_str(), none.as_str()), ("", ""));
    assert!(again.contains("rule must name a live rule"), "{again}");

    Ok(())
}

#[test]
fn a_sqlite_file_keeps_the_standing_decisions_of_a_project() -> TestResult {
    // Arrange
    let roster = Roster::new()?;

    // Act
    let decided = roster.run(&[
        "decision",
        "set",
        "acme",
        "merge",
        "Merge green pull requests",
    ])?;
    let decisions: serde_json::Value =
        serde_json::from_str(&roster.run(&["decision", "list", "acme", "--json"])?)?;
    let always = roster.refused(&["decision", "set", "acme", "release", "Yes"])?;
    let revoked = roster.run(&["decision", "revoke", "acme", "merge"])?;
    let none = roster.run(&["decision", "list", "acme"])?;
    let unconfigured = operate(&["project", "list"], &[])?;

    // Assert
    assert_eq!(decided, "merge\talice\tMerge green pull requests\n");
    assert_eq!(decisions[0]["topic"], "merge");
    assert!(always.contains("sync-server failed"), "{always}");
    assert_eq!((revoked.as_str(), none.as_str()), ("", ""));
    assert_eq!(unconfigured.0, Some(1));
    assert!(
        unconfigured.2.contains("no store is configured"),
        "{}",
        unconfigured.2
    );

    Ok(())
}
