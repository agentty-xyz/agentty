//! Tests of the calls to Sync, against a fake server.

use ag_sync_types::usage::{Basis, Figures, UsageReport};
use serde_json::{Value, json};
use wiremock::matchers::{header, headers, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::sync::{CallError, SetupError, Sync};
use crate::test_support::TestResult;

/// Returns a server that gives `answer` to every call of its MCP endpoint.
async fn server(answer: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp/acme"))
        .and(header("authorization", "Bearer made-up"))
        .and(headers(
            "accept",
            vec!["application/json", "text/event-stream"],
        ))
        .respond_with(answer)
        .mount(&server)
        .await;

    server
}

/// Returns the project `acme` on `server`.
fn acme(server: &MockServer) -> TestResult<Sync> {
    Ok(Sync::new(
        &format!("{}/mcp/acme", server.uri()),
        "acme".to_owned(),
        "made-up".to_owned(),
    )?)
}

/// Returns the arguments of the only call `server` got.
async fn arguments(server: &MockServer) -> TestResult<Value> {
    let requests = server.received_requests().await.unwrap_or_default();
    assert_eq!(requests.len(), 1);
    let body: Value = requests[0].body_json()?;
    assert_eq!(body["jsonrpc"], "2.0");
    assert_eq!(body["method"], "tools/call");
    assert_eq!(body["params"]["name"], "report_usage");

    Ok(body["params"]["arguments"].clone())
}

#[tokio::test]
async fn a_report_sends_its_figures_and_leaves_out_what_is_unknown() -> TestResult {
    // Arrange
    let server = server(
        ResponseTemplate::new(200)
            .set_body_json(json!({ "result": { "content": [], "isError": false } })),
    )
    .await;
    let report = UsageReport {
        as_of_ms: Some(9),
        basis: Some(Basis::Measured),
        figures: Figures {
            active_seconds: Some(4),
            cached_input_tokens: Some(2),
            input_tokens: Some(3),
            output_tokens: Some(1),
            ..Figures::default()
        },
        label: Some("helper".to_owned()),
        measured_by: Some("ag-usage".to_owned()),
        model: Some("model-a".to_owned()),
        source: "run-1".to_owned(),
    };

    // Act
    acme(&server)?.report(7, &report).await?;

    // Assert
    assert_eq!(
        arguments(&server).await?,
        json!({
            "active_seconds": 4,
            "as_of_ms": 9,
            "basis": "measured",
            "cached_input_tokens": 2,
            "input_tokens": 3,
            "label": "helper",
            "measured_by": "ag-usage",
            "model": "model-a",
            "number": 7,
            "output_tokens": 1,
            "project": "acme",
            "source": "run-1",
        })
    );

    Ok(())
}

#[tokio::test]
async fn a_withdrawal_names_only_the_source() -> TestResult {
    // Arrange
    let server = server(ResponseTemplate::new(200).set_body_json(json!({ "result": {} }))).await;

    // Act
    acme(&server)?.withdraw(7, "run-1").await?;

    // Assert
    assert_eq!(
        arguments(&server).await?,
        json!({ "number": 7, "project": "acme", "remove": true, "source": "run-1" })
    );

    Ok(())
}

#[tokio::test]
async fn a_refusal_with_the_status_of_a_success_is_a_failure() -> TestResult {
    // Arrange
    let refusal = json!({ "result": {
        "content": [{ "text": "No task\n #7\u{1b}[2J.", "type": "text" }],
        "isError": true,
    } });

    // Act and assert
    for (answer, expected) in [
        (refusal, "refused: No task #7[2J."),
        (json!({ "result": { "isError": true } }), "refused: "),
        (
            json!({ "error": { "code": -32602, "message": "No such tool" } }),
            "refused: No such tool",
        ),
    ] {
        let server = server(ResponseTemplate::new(200).set_body_json(answer)).await;
        let error = acme(&server)?.withdraw(7, "run-1").await.err();

        assert!(matches!(error, Some(CallError::Refused(_))), "{error:?}");
        assert_eq!(
            error.map(|error| error.to_string()).as_deref(),
            Some(expected)
        );
    }

    Ok(())
}

#[tokio::test]
async fn an_answer_that_is_not_one_of_sync_is_told_from_a_refusal() -> TestResult {
    // Act and assert
    for (answer, expected) in [
        (ResponseTemplate::new(401), "Sync answered 401 Unauthorized"),
        (
            ResponseTemplate::new(307).insert_header("location", "/elsewhere"),
            "Sync answered 307 Temporary Redirect",
        ),
        (
            ResponseTemplate::new(200).set_body_json(json!({})),
            "Sync's answer holds no result",
        ),
        (
            ResponseTemplate::new(200).set_body_string("<html>"),
            "error decoding response body",
        ),
    ] {
        let server = server(answer).await;
        let error = acme(&server)?.withdraw(7, "run-1").await.err();

        assert!(matches!(error, Some(CallError::Unanswered(_))), "{error:?}");
        let text = error.map_or_default(|error| error.to_string());
        assert!(text.starts_with(expected), "{text}");
        assert!(!text.contains("made-up"));
    }

    Ok(())
}

#[tokio::test]
async fn a_server_that_cannot_be_reached_is_no_refusal() -> TestResult {
    // Arrange
    let sync = Sync::new(
        "http://127.0.0.1:1/mcp/acme",
        "acme".to_owned(),
        "made-up".to_owned(),
    )?;

    // Act
    let error = sync.withdraw(7, "run-1").await.err();

    // Assert
    assert!(matches!(error, Some(CallError::Unanswered(_))), "{error:?}");
    let text = error.map_or_default(|error| error.to_string());
    assert!(!text.contains("127.0.0.1"), "{text}");

    Ok(())
}

#[test]
fn a_token_goes_only_over_https_or_to_this_machine() {
    // Arrange
    let open = |url: &str| Sync::new(url, "acme".to_owned(), "made-up".to_owned()).err();

    // Act and assert
    for url in [
        "https://sync.example.com/mcp/acme",
        "http://127.0.0.1:8788/mcp/acme",
        "http://localhost:8788/mcp/acme",
        "http://[::1]:8788/mcp/acme",
    ] {
        assert!(open(url).is_none(), "{url}");
    }
    for url in [
        "http://sync.example.com/mcp/acme",
        "http://192.0.2.1/mcp/acme",
        "http://localhost.example.com/mcp/acme",
        "ftp://localhost/mcp/acme",
        "https://secret@sync.example.com/mcp/acme",
        "https://:secret@sync.example.com/mcp/acme",
        "https://sync.example.com/mcp/acme?token=secret",
        "https://sync.example.com/mcp/acme#secret",
        "sync.example.com",
        "",
    ] {
        let error = open(url);

        assert!(matches!(error, Some(SetupError::Address)), "{url}");
        let text = error.map_or_default(|error| error.to_string());
        assert!(text.contains("must be an https URL"), "{text}");
        assert!(!text.contains("secret"), "{text}");
    }
}
