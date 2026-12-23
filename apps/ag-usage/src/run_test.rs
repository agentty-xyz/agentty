//! Tests of the catch-up, from hand-written records to a fake Sync.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::Path;

use clap::Parser;
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};
use wiremock::matchers::{body_partial_json, method};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::config::Cli;
use crate::run::{catch_up, figures_text, tasks_text};
use crate::test_support::{START_MS, TestResult, call, given, noted, response, write};

/// The file of a session that coordinates helpers.
const SESSION: &str = "secret-path/0a1b2c3d-0000-4000-8000-00000000000f.jsonl";

/// What a catch-up printed, with its status.
struct Finished {
    err: String,
    out: String,
    status: u8,
}

/// An output that takes `left` more writes and then fails.
struct Closing {
    left: usize,
}

impl Write for Closing {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.left = self
            .left
            .checked_sub(1)
            .ok_or_else(|| io::Error::other("closed"))?;

        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Runs the catch-up on `records` against `server`, or dry without one.
async fn run(records: &Path, server: Option<&str>, token: Option<&str>) -> TestResult<Finished> {
    let folder = records.display().to_string();
    let mut arguments = vec!["ag-usage", "--project", "acme", "--records", &folder];
    arguments.extend(server.map_or(vec!["--dry-run"], |server| vec!["--server", server]));
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = catch_up(
        Cli::try_parse_from(arguments)?,
        token.map(str::to_owned),
        START_MS + 60_000,
        (&mut out, &mut err),
    )
    .await;

    Ok(Finished {
        err: String::from_utf8(err)?,
        out: String::from_utf8(out)?,
        status,
    })
}

/// Returns records of a session on the tasks 7 and 8, of two helpers on the
/// task 7, of one on the task 9, of one on another project, and of one that
/// names no task and only reads the task 7.
fn records() -> TestResult<TempDir> {
    let folder = tempdir()?;
    let helper = |id: &str| format!("secret-path/session/subagents/agent-{id}.jsonl");
    let mut elsewhere = noted("r5", &[7]);
    elsewhere[1]["message"]["content"][0]["input"]["project"] = json!("atlas");
    let reads = call("c1", "mcp__sync__get_task", &json!({ "number": 7 }));
    write(folder.path(), SESSION, &noted("r1", &[7, 8]))?;
    write(folder.path(), &helper("a1"), &noted("r2", &[7]))?;
    write(folder.path(), &helper("a2"), &noted("r3", &[7]))?;
    write(
        folder.path(),
        &helper("a3"),
        &[
            given(0, "Review it.\nSync task: #9"),
            response("r4", 30, &json!([])),
        ],
    )?;
    write(folder.path(), &helper("a4"), &elsewhere)?;
    write(
        folder.path(),
        &helper("a5"),
        &[given(0, "Look"), response("r6", 30, &json!([reads]))],
    )?;

    Ok(folder)
}

/// Mounts the answer `result` to the calls whose arguments hold `arguments`.
async fn answers(server: &MockServer, arguments: Value, answer: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(body_partial_json(
            json!({ "params": { "arguments": arguments } }),
        ))
        .respond_with(answer)
        .mount(server)
        .await;
}

/// Returns the answer of a call that was taken.
fn taken() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({ "result": { "isError": false } }))
}

/// Returns the answer of a call that was refused.
fn refused() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "result": { "content": [{ "text": "No such task." }], "isError": true },
    }))
}

/// Returns what Sync holds after the calls `server` got: the input of each
/// source of each task.
async fn held(server: &MockServer) -> TestResult<BTreeMap<(u64, String), u64>> {
    let mut held = BTreeMap::new();
    for request in server.received_requests().await.unwrap_or_default() {
        let body: Value = request.body_json()?;
        let arguments = &body["params"]["arguments"];
        let key = (
            arguments["number"].as_u64().ok_or("no number")?,
            arguments["source"].as_str().ok_or("no source")?.to_owned(),
        );
        if arguments["remove"] == true {
            held.remove(&key);
        } else {
            let input = arguments["input_tokens"].as_u64().ok_or("no input")?;
            held.insert(key, input);
        }
    }

    Ok(held)
}

#[tokio::test]
async fn a_dry_run_prints_every_total_and_needs_no_server_and_no_token() -> TestResult {
    // Arrange
    let folder = records()?;

    // Act
    let finished = run(folder.path(), None, None).await?;

    // Assert
    let one = "input_tokens 100, cached_input_tokens 70, output_tokens 5, active_seconds 30";
    let two = "input_tokens 200, cached_input_tokens 140, output_tokens 10, active_seconds 60";
    let three = "input_tokens 300, cached_input_tokens 210, output_tokens 15, active_seconds 90";
    assert_eq!(
        finished.out,
        format!(
            "Dry run, nothing sent. Would report to acme, from runs active in the last 7 days:\n- \
             #7: 2 sources, {two}\n- #9: 1 source, {one}\nTotal: 3 sources, {three}\nWould \
             withdraw up to 1 earlier reports, of runs that now name another task or whose \
             responses count for another run.\nLeft out, because they belong to no single \
             task:\n- A session that names #7, #8: {one}\nSeveral tasks: 1 session, 0 helpers, \
             {one}\nNo task: 0 sessions, 1 helper, {one}\nAnother project: 0 sessions, 1 helper, \
             {one}\nTotal left out: 1 session, 2 helpers, {three}\n"
        )
    );
    assert_eq!(finished.err, "");
    assert_eq!(finished.status, 0);

    Ok(())
}

#[tokio::test]
async fn running_twice_leaves_the_same_totals_and_sends_only_figures_and_names() -> TestResult {
    // Arrange
    let folder = records()?;
    let server = MockServer::start().await;
    answers(&server, json!({}), taken()).await;

    // Act
    let first = run(folder.path(), Some(&server.uri()), Some("made-up")).await?;
    let after_first = held(&server).await?;
    let second = run(folder.path(), Some(&server.uri()), Some("made-up")).await?;
    let after_second = held(&server).await?;

    // Assert
    assert_eq!(first.status, 0, "{}{}", first.out, first.err);
    assert!(first.out.starts_with("Reported to acme,"), "{}", first.out);
    assert!(!first.out.contains("withdraw"), "{}", first.out);
    assert_eq!(first.out, second.out);
    assert_eq!(after_first, after_second);
    let tasks: Vec<u64> = after_first.keys().map(|(task, _)| *task).collect();
    assert_eq!(tasks, [7, 7, 9]);
    assert!(after_first.values().all(|input| *input == 100));
    for request in server.received_requests().await.unwrap_or_default() {
        let body = String::from_utf8(request.body)?;
        assert!(!body.contains("secret"), "{body}");
        for id in ["\"a1\"", "agent-", "0a1b2c3d", "claim_id"] {
            assert!(!body.contains(id), "{id}: {body}");
        }
    }

    Ok(())
}

#[tokio::test]
async fn a_refused_report_is_printed_and_left_out_of_the_totals() -> TestResult {
    // Arrange
    let folder = records()?;
    let server = MockServer::start().await;
    answers(&server, json!({ "number": 9 }), refused()).await;
    answers(&server, json!({ "remove": true }), refused()).await;
    answers(&server, json!({}), taken()).await;

    // Act
    let finished = run(folder.path(), Some(&server.uri()), Some("made-up")).await?;

    // Assert
    assert_eq!(finished.status, 1);
    assert!(finished.out.contains("Not withdrawn, #7 run-"));
    assert!(finished.out.contains("Not reported, #9 run-"));
    assert!(finished.out.contains(": refused: No such task.\n"));
    assert!(finished.out.contains("- #7: 2 sources"));
    assert!(!finished.out.contains("- #9:"));
    assert!(finished.out.contains("Total: 2 sources"));

    Ok(())
}

#[tokio::test]
async fn a_call_without_an_answer_stops_the_sending() -> TestResult {
    // Act and assert
    for (withdrawal, status, calls) in [
        (ResponseTemplate::new(503), "Sync answered 503", 1),
        (taken(), "Sync answered 404", 2),
    ] {
        let folder = records()?;
        let server = MockServer::start().await;
        answers(&server, json!({ "remove": true }), withdrawal).await;
        let finished = run(folder.path(), Some(&server.uri()), Some("made-up")).await?;

        assert_eq!(finished.status, 1);
        for part in [
            status,
            "Stopped sending.",
            "Total: 0 sources, nothing counted",
        ] {
            assert!(finished.out.contains(part), "{part}: {}", finished.out);
        }
        let requests = server.received_requests().await.unwrap_or_default();
        assert_eq!(requests.len(), calls, "{status}");
    }

    Ok(())
}

#[tokio::test]
async fn an_unknown_record_shape_is_printed_and_fails_the_catch_up() -> TestResult {
    // Arrange
    let folder = tempdir()?;
    let mut records = noted("r1", &[7]);
    records.push(json!({ "text": "secret" }));
    write(folder.path(), "secret-path/agent-a1.jsonl", &records)?;

    // Act
    let finished = run(folder.path(), None, None).await?;

    // Assert
    assert_eq!(finished.status, 1);
    assert!(!finished.out.contains("- #7"), "{}", finished.out);
    assert!(
        finished
            .out
            .ends_with("\nNot counted, agent-a1.jsonl: line 3: not a JSON record with a type\n"),
        "{}",
        finished.out
    );

    Ok(())
}

#[tokio::test]
async fn a_catch_up_that_cannot_start_says_why() -> TestResult {
    // Arrange
    let folder = tempdir()?;
    let missing = folder.path().join("missing");

    // Act
    let tokenless = run(folder.path(), Some("http://127.0.0.1:1"), None).await?;
    let folderless = run(&missing, None, None).await?;
    let insecure = run(
        folder.path(),
        Some("http://sync.example.com/mcp/acme"),
        Some("made-up"),
    )
    .await?;

    // Assert
    assert_eq!(
        (tokenless.status, tokenless.err.as_str()),
        (1, "ag-usage: set AGENTTY_SYNC_TOKEN to your Sync token\n")
    );
    assert_eq!((insecure.status, insecure.out.as_str()), (1, ""));
    assert!(
        insecure
            .err
            .starts_with("ag-usage: the server's address must be an https URL"),
        "{}",
        insecure.err
    );
    assert_eq!(folderless.status, 1);
    assert!(
        folderless
            .err
            .starts_with("ag-usage: cannot list the records in "),
        "{}",
        folderless.err
    );

    Ok(())
}

#[tokio::test]
async fn an_output_that_closes_at_any_point_fails_the_catch_up() -> TestResult {
    // Arrange
    let folder = records()?;
    let records = folder.path().display().to_string();
    let server = MockServer::start().await;
    answers(&server, json!({}), ResponseTemplate::new(503)).await;
    let address = server.uri();

    // Act and assert
    for mode in [vec!["--dry-run"], vec!["--server", &address]] {
        let mut arguments = vec!["ag-usage", "--project", "acme", "--records", &records];
        arguments.extend(mode);
        let mut writes = 0;
        loop {
            let mut out = Closing { left: writes };
            let mut err = Vec::new();
            catch_up(
                Cli::try_parse_from(&arguments)?,
                Some("made-up".to_owned()),
                START_MS + 60_000,
                (&mut out, &mut err),
            )
            .await;
            if err.is_empty() {
                break;
            }
            assert_eq!(String::from_utf8(err)?, "ag-usage: closed\n");
            writes += 1;
        }
        assert!(writes > 0, "{arguments:?}");
    }

    Ok(())
}

#[test]
fn a_long_list_of_tasks_is_cut() {
    // Act
    let text = tasks_text(&BTreeSet::from_iter(1..=12));

    // Assert
    assert_eq!(text, "#1, #2, #3, #4, #5, #6, #7, #8, #9, #10 and 2 more");
    assert_eq!(
        figures_text(&ag_sync_types::usage::Figures::default()),
        "nothing counted"
    );
}
